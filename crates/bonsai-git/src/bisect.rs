//! Bisecting: a binary search through history for the commit that
//! introduced a bug (CONTEXT.md: Bisect).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::{Error, InProgress, Oid, Repository, Result};

/// How the commit being tested behaved. `Good` is the old state and `Bad`
/// the new one: when looking for a fix, `Good` means still broken and
/// `Bad` means fixed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BisectVerdict {
    Good,
    Bad,
    /// It can't be tested, for example because it doesn't build.
    Skip,
}

/// What a bisect looks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BisectGoal {
    /// The first commit that has a problem (Git's good and bad).
    #[default]
    Bug,
    /// The first commit that fixed something (old "broken", new "fixed").
    Fix,
}

impl BisectGoal {
    /// Git's terms for the old and the new state.
    #[must_use]
    pub fn terms(self) -> (&'static str, &'static str) {
        match self {
            Self::Bug => ("good", "bad"),
            Self::Fix => ("broken", "fixed"),
        }
    }
}

/// The words a bisect in progress uses for the old and the new state:
/// good and bad unless it was started with other terms.
#[derive(Clone, Debug, PartialEq, Eq)]
struct BisectTerms {
    old: String,
    new: String,
}

impl BisectTerms {
    fn goal(&self) -> BisectGoal {
        if (self.old.as_str(), self.new.as_str()) == BisectGoal::Fix.terms() {
            BisectGoal::Fix
        } else {
            BisectGoal::Bug
        }
    }
}

impl BisectVerdict {
    fn command(self, terms: &BisectTerms) -> &str {
        match self {
            Self::Good => &terms.old,
            Self::Bad => &terms.new,
            Self::Skip => "skip",
        }
    }
}

/// Which commits a new bisect considers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BisectScope {
    /// Only the branch's own line: each merge stands for the branch it
    /// brought in (`--first-parent`), so a bisect blames a merge rather
    /// than a commit on a merged branch.
    pub first_parent: bool,
    /// Only commits that changed these paths.
    pub paths: Vec<std::path::PathBuf>,
}

impl BisectScope {
    /// The scope in a few words, such as "first parents only, in src/";
    /// `None` for every commit.
    #[must_use]
    pub fn describe(&self) -> Option<String> {
        let paths = match self.paths.as_slice() {
            [] => None,
            [one] => Some(format!("changing {}", one.display())),
            [one, rest @ ..] => Some(format!(
                "changing {} and {} more",
                one.display(),
                rest.len()
            )),
        };
        match (self.first_parent, paths) {
            (false, None) => None,
            (true, None) => Some("First parents only".to_owned()),
            (false, Some(paths)) => Some(format!("Only commits {paths}")),
            (true, Some(paths)) => Some(format!("First parents only, {paths}")),
        }
    }
}

/// A commit named in a bisect, with its summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BisectCommit {
    pub oid: Oid,
    pub summary: String,
}

/// Where a bisect stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BisectState {
    /// The newest commit known to be bad.
    pub bad: Option<Oid>,
    /// Commits known to be good.
    pub good: Vec<Oid>,
    pub skipped: Vec<Oid>,
    /// The commit checked out for testing.
    pub current: Option<BisectCommit>,
    /// Commits that could still be the first bad one, counting `bad`.
    pub candidates: usize,
    /// The first bad commit (or, looking for a fix, the first fixed one),
    /// once found.
    pub found: Option<BisectCommit>,
    pub goal: BisectGoal,
    /// Which commits the bisect considers, as it was started.
    pub scope: BisectScope,
    /// The newest mark made after the start, which
    /// [`Repository::bisect_undo_mark`] takes back.
    pub last_mark: Option<BisectMark>,
}

/// One mark in the bisect log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BisectMark {
    /// What the commit was marked: the bisect's old or new term, or `skip`.
    pub term: String,
    pub oid: Oid,
}

impl BisectState {
    /// Roughly how many more tests it takes: log2 of the candidates.
    #[must_use]
    pub fn steps_left(&self) -> u32 {
        if self.found.is_some() || self.candidates <= 1 {
            0
        } else {
            (self.candidates - 1).bit_width()
        }
    }

    /// Whether Git still needs a good or a bad commit before it can search.
    #[must_use]
    pub fn needs_more_marks(&self) -> bool {
        self.found.is_none() && (self.bad.is_none() || self.good.is_empty())
    }
}

impl Repository {
    fn bisect_git<I, S>(&self, args: I) -> Result<String>
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        Ok(self
            .git()
            .run(&self.git().command(args).cwd(self.root()))?
            .stdout_lossy())
    }

    fn refuse_if_busy(&self) -> Result<()> {
        if let Some(operation) = self.in_progress() {
            return Err(Error::Refused(format!(
                "Finish the {} in progress before bisecting.",
                match operation {
                    InProgress::Bisect => "bisect",
                    InProgress::Merge => "merge",
                    InProgress::Rebase | InProgress::ApplyMailbox => "rebase",
                    InProgress::CherryPick => "cherry-pick",
                    InProgress::Revert => "revert",
                }
            )));
        }
        Ok(())
    }

    fn bisect_start_empty(&self, goal: BisectGoal, scope: &BisectScope) -> Result<()> {
        self.refuse_if_busy()?;
        let mut args: Vec<OsString> = vec!["bisect".into(), "start".into()];
        if goal == BisectGoal::Fix {
            let (old, new) = goal.terms();
            args.push(format!("--term-old={old}").into());
            args.push(format!("--term-new={new}").into());
        }
        if scope.first_parent {
            args.push("--first-parent".into());
        }
        args.push("--".into());
        args.extend(
            self.bisect_paths(scope)
                .iter()
                .map(|p| p.as_os_str().to_owned()),
        );
        self.bisect_git(args)?;
        Ok(())
    }

    /// The terms of the bisect in progress, from `BISECT_TERMS` (the new
    /// term, then the old), which Git writes once they're known.
    fn bisect_terms(&self) -> BisectTerms {
        let file = self
            .bisect_git(["rev-parse", "--git-path", "BISECT_TERMS"])
            .ok()
            .map(|path| self.root().join(path.trim()))
            .and_then(|path| std::fs::read_to_string(path).ok())
            .unwrap_or_default();
        let mut lines = file.lines().map(str::trim);
        match (lines.next(), lines.next()) {
            (Some(new), Some(old)) if !new.is_empty() && !old.is_empty() => BisectTerms {
                old: old.to_owned(),
                new: new.to_owned(),
            },
            _ => BisectTerms {
                old: "good".to_owned(),
                new: "bad".to_owned(),
            },
        }
    }

    /// The paths a bisect over `scope` looks at. History follows a single
    /// file back through its renames, so the bisect takes every name it
    /// had too, or it couldn't test commits from before a rename.
    fn bisect_paths(&self, scope: &BisectScope) -> Vec<std::path::PathBuf> {
        let [path] = scope.paths.as_slice() else {
            return scope.paths.clone();
        };
        if !self.is_file(path) {
            return scope.paths.clone();
        }
        let mut names = vec![path.clone()];
        let mut args: Vec<OsString> = vec![
            "log".into(),
            "--follow".into(),
            "--name-only".into(),
            "--format=".into(),
            "-z".into(),
            "HEAD".into(),
            "--".into(),
        ];
        args.push(path.as_os_str().to_owned());
        if let Ok(output) = self.git().run(&self.git().command(args).cwd(self.root())) {
            for name in output.stdout.split(|b| *b == 0) {
                let name = String::from_utf8_lossy(name);
                let name = name.trim_matches('\n');
                if !name.is_empty() && !names.iter().any(|known| known.as_os_str() == name) {
                    names.push(name.into());
                }
            }
        }
        names
    }

    /// The scope of the bisect in progress: Git keeps `--first-parent` as
    /// `BISECT_FIRST_PARENT` and the paths, shell-quoted, in `BISECT_NAMES`.
    fn bisect_scope(&self) -> BisectScope {
        let file = |name: &str| {
            self.bisect_git(["rev-parse", "--git-path", name])
                .ok()
                .map(|path| self.root().join(path.trim()))
        };
        let first_parent = file("BISECT_FIRST_PARENT").is_some_and(|path| path.exists());
        let names = file("BISECT_NAMES")
            .and_then(|path| std::fs::read_to_string(path).ok())
            .unwrap_or_default();
        BisectScope {
            first_parent,
            // Git keeps the `--` it was given, too.
            paths: unquote_names(&names)
                .into_iter()
                .skip_while(|name| name == "--")
                .map(std::path::PathBuf::from)
                .collect(),
        }
    }

    /// Starts a bisect between a bad commit and one or more good ones, and
    /// checks out the first commit to test.
    pub fn bisect_start(&self, bad: &str, good: &[&str]) -> Result<BisectState> {
        self.refuse_if_busy()?;
        // Git logs the start as typed, and taking back a mark replays the
        // log: object names keep the range from moving with a branch.
        let mut args: Vec<OsString> = vec!["bisect".into(), "start".into()];
        for rev in std::iter::once(&bad).chain(good) {
            let oid = self.bisect_git([
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{rev}^{{commit}}"),
            ])?;
            args.push(oid.trim().into());
        }
        args.push("--".into());
        self.bisect_git(args)?;
        self.require_bisect()
    }

    fn require_bisect(&self) -> Result<BisectState> {
        self.bisect_state()?
            .ok_or_else(|| Error::Refused("No bisect is in progress.".to_owned()))
    }

    /// Marks the commit being tested, and checks out the next one.
    pub fn bisect_mark(&self, verdict: BisectVerdict) -> Result<BisectState> {
        let terms = self.bisect_terms();
        self.bisect_git(["bisect", verdict.command(&terms)])?;
        self.require_bisect()
    }

    /// Marks a given commit, such as one picked in History, starting a
    /// bisect for `goal` first when none is in progress.
    pub fn bisect_mark_commit(
        &self,
        oid: &str,
        verdict: BisectVerdict,
        goal: BisectGoal,
    ) -> Result<BisectState> {
        self.bisect_mark_commit_in(oid, verdict, goal, &BisectScope::default())
    }

    /// [`Self::bisect_mark_commit`], a new bisect considering only the
    /// commits `scope` allows. A bisect in progress keeps its own scope.
    pub fn bisect_mark_commit_in(
        &self,
        oid: &str,
        verdict: BisectVerdict,
        goal: BisectGoal,
        scope: &BisectScope,
    ) -> Result<BisectState> {
        if self.in_progress() == Some(InProgress::Bisect) {
            let running = self.bisect_terms().goal();
            if running != goal {
                return Err(Error::Refused(format!(
                    "You're already looking for {}. Stop that bisect first.",
                    match running {
                        BisectGoal::Bug => "the first bad commit",
                        BisectGoal::Fix => "the commit that fixed it",
                    }
                )));
            }
        } else {
            self.bisect_start_empty(goal, scope)?;
        }
        let terms = self.bisect_terms();
        self.bisect_git(["bisect", verdict.command(&terms), oid])?;
        self.require_bisect()
    }

    /// Runs `command` through `sh -c` at each step: exit 0 means good, 125
    /// skip, and any other code up to 127 bad. Returns once Git finds the
    /// first bad commit or gives up.
    ///
    /// Looking for a fix, the command passes on fixed commits instead: exit
    /// 0 means fixed, and other codes up to 127 still broken.
    pub fn bisect_run(&self, command: &str) -> Result<BisectState> {
        match self.bisect_terms().goal() {
            BisectGoal::Bug => {
                self.bisect_git(["bisect", "run", "sh", "-c", command])?;
            }
            // Git takes exit 0 as the old state, so swap 0 with failure. A
            // command that can't run (126, 127) stops the bisect rather than
            // count as broken. The command goes in as an argument, so its
            // text can't change the wrapper.
            BisectGoal::Fix => {
                self.bisect_git([
                    "bisect",
                    "run",
                    "sh",
                    "-c",
                    "sh -c \"$1\"; status=$?; \
                     if [ $status -eq 0 ]; then exit 1; \
                     elif [ $status -eq 125 ] || [ $status -ge 128 ]; then exit $status; \
                     elif [ $status -ge 126 ]; then exit 255; \
                     else exit 0; fi",
                    "sh",
                    command,
                ])?;
            }
        }
        self.require_bisect()
    }

    /// Takes back the last mark, as if it had never been made: Git
    /// replays the bisect's log without it, which checks out the commit
    /// Git picks next. Marks given when the bisect started stay. When the
    /// replay fails, the whole log is replayed to put the bisect back.
    ///
    /// # Errors
    /// When there is no mark to take back, or Git can't replay.
    pub fn bisect_undo_mark(&self) -> Result<BisectState> {
        let log = self.bisect_git(["bisect", "log"])?;
        let Some(kept) = without_last_mark(&log) else {
            return Err(Error::Refused("There's no mark to take back.".to_owned()));
        };
        if let Err(error) = self.bisect_replay(&kept) {
            let _ = self.bisect_replay(&log);
            return Err(error);
        }
        self.require_bisect()
    }

    fn bisect_replay(&self, log: &str) -> Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or_default(|time| time.as_nanos());
        let file = self.git_dir().join(format!(
            "BONSAI_BISECT_REPLAY-{}-{nanos}",
            std::process::id()
        ));
        std::fs::write(&file, log).map_err(|source| Error::Io {
            path: file.clone(),
            source,
        })?;
        let replayed = self.bisect_git([
            OsString::from("bisect"),
            "replay".into(),
            file.clone().into_os_string(),
        ]);
        let _ = std::fs::remove_file(&file);
        replayed.map(drop)
    }

    /// Ends the bisect and returns to the branch it started from.
    pub fn bisect_reset(&self) -> Result<()> {
        self.bisect_git(["bisect", "reset"])?;
        Ok(())
    }

    /// The bisect in progress, or `None`.
    pub fn bisect_state(&self) -> Result<Option<BisectState>> {
        if self.in_progress() != Some(InProgress::Bisect) {
            return Ok(None);
        }
        let refs = self.bisect_git([
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "refs/bisect/",
        ])?;
        let terms = self.bisect_terms();
        let (old, new) = (terms.old.as_str(), terms.new.as_str());
        let mut state = BisectState {
            goal: terms.goal(),
            scope: self.bisect_scope(),
            ..BisectState::default()
        };
        for line in refs.lines() {
            let Some((oid, name)) = line.split_once(' ') else {
                continue;
            };
            let oid = Oid::new(oid);
            if name.strip_prefix("refs/bisect/") == Some(new) {
                state.bad = Some(oid);
            } else if name
                .strip_prefix("refs/bisect/")
                .and_then(|rest| rest.strip_prefix(old))
                .is_some_and(|rest| rest.starts_with('-'))
            {
                state.good.push(oid);
            } else if name.starts_with("refs/bisect/skip-") {
                state.skipped.push(oid);
            }
        }
        let log = self.bisect_git(["bisect", "log"])?;
        state.last_mark = last_mark(&log);
        if let Some(found) = log
            .lines()
            .find_map(|line| line.strip_prefix(&format!("# first {new} commit: [")))
            && let Some((oid, summary)) = found.split_once("] ")
        {
            state.found = Some(BisectCommit {
                oid: Oid::new(oid),
                summary: summary.to_owned(),
            });
        }
        let head = self.bisect_git(["log", "-1", "--format=%H%x00%s", "HEAD"])?;
        if let Some((oid, summary)) = head.trim_end_matches('\n').split_once('\0') {
            state.current = Some(BisectCommit {
                oid: Oid::new(oid),
                summary: summary.to_owned(),
            });
        }
        if let Some(bad) = &state.bad {
            let mut args = vec![
                "rev-list".to_owned(),
                "--count".to_owned(),
                bad.as_str().to_owned(),
            ];
            if state.scope.first_parent {
                args.push("--first-parent".to_owned());
            }
            if !state.good.is_empty() {
                args.push("--not".to_owned());
                args.extend(state.good.iter().map(|g| g.as_str().to_owned()));
            }
            args.push("--".to_owned());
            args.extend(
                state
                    .scope
                    .paths
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned()),
            );
            state.candidates = self.bisect_git(args)?.trim().parse().unwrap_or_default();
        }
        Ok(Some(state))
    }
}

/// Whether a bisect log line starts a bisect (and not, say, marks a
/// commit with a term like `started`).
fn is_start(line: &str) -> bool {
    line.strip_prefix("git bisect start")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

/// Where the last mark after the start is in the log's lines.
fn last_mark_line(lines: &[&str]) -> Option<(usize, usize)> {
    let start = lines.iter().rposition(|line| is_start(line))?;
    let mark = lines
        .iter()
        .rposition(|line| line.starts_with("git bisect ") && !is_start(line))
        .filter(|mark| *mark > start)?;
    Some((start, mark))
}

/// The last mark made after the start.
fn last_mark(log: &str) -> Option<BisectMark> {
    let lines: Vec<&str> = log.lines().collect();
    let (_, mark) = last_mark_line(&lines)?;
    let (term, oid) = lines[mark].strip_prefix("git bisect ")?.split_once(' ')?;
    Some(BisectMark {
        term: term.to_owned(),
        oid: Oid::new(oid.trim()),
    })
}

/// A bisect log without its last mark after the start, and the comment
/// lines Git wrote with it and after it; `None` when there is none.
fn without_last_mark(log: &str) -> Option<String> {
    let lines: Vec<&str> = log.lines().collect();
    let (start, mark) = last_mark_line(&lines)?;
    let mut cut = mark;
    while cut > start + 1 && lines[cut - 1].starts_with('#') {
        cut -= 1;
    }
    let mut kept = lines[..cut].join("\n");
    kept.push('\n');
    Some(kept)
}

/// The words of `BISECT_NAMES`: each in single quotes, a quote inside
/// written `'\''`, and words apart by spaces.
fn unquote_names(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    let mut started = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                quoted = !quoted;
                started = true;
            }
            '\\' if !quoted => {
                if let Some(next) = chars.next() {
                    word.push(next);
                }
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            c => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

/// The file in a worktree's own Git folder that says Bonsai made it to
/// bisect in, holding the main worktree's path.
const BISECT_WORKTREE_MARKER: &str = "bonsai-bisect";

impl Repository {
    /// A free folder next to this worktree for bisecting in: `<name>-bisect`,
    /// numbered when taken, or still registered as a worktree after its
    /// folder was deleted.
    #[must_use]
    pub fn bisect_worktree_path(&self) -> PathBuf {
        let registered: Vec<PathBuf> = self
            .worktrees()
            .map_or_default(|list| list.into_iter().map(|w| w.path).collect());
        let root = self.root();
        let name = root
            .file_name()
            .map_or_else(|| "repository".into(), |name| name.to_string_lossy());
        let parent = root.parent().unwrap_or(root);
        (1..=1000)
            .map(|n| {
                parent.join(if n == 1 {
                    format!("{name}-bisect")
                } else {
                    format!("{name}-bisect-{n}")
                })
            })
            .find(|path| !path.exists() && !registered.contains(path))
            .unwrap_or_else(|| parent.join(format!("{name}-bisect")))
    }

    /// Moves the bisect in progress to a new worktree at `path`, so its
    /// checkouts leave this one, and its uncommitted changes, alone: the
    /// marks are replayed there, and this worktree goes back to where the
    /// bisect started.
    ///
    /// # Errors
    /// When no bisect is in progress, or Git can't make the worktree or
    /// replay the marks; this worktree's bisect is then left as it was.
    pub fn move_bisect_to_worktree(&self, path: &Path) -> Result<()> {
        if self.in_progress() != Some(InProgress::Bisect) {
            return Err(Error::Refused("No bisect is in progress.".to_owned()));
        }
        let log = self.bisect_git(["bisect", "log"])?;
        let git = self.git();
        git.run(
            &git.command([
                OsString::from("worktree"),
                "add".into(),
                "--detach".into(),
                path.as_os_str().to_owned(),
                "HEAD".into(),
            ])
            .cwd(self.root()),
        )?;
        let moved = Self::discover(git, path).and_then(|worktree| {
            std::fs::write(
                worktree.git_dir().join(BISECT_WORKTREE_MARKER),
                self.root().to_string_lossy().as_bytes(),
            )
            .map_err(|source| Error::Io {
                path: worktree.git_dir().join(BISECT_WORKTREE_MARKER),
                source,
            })?;
            worktree.bisect_replay(&log)
        });
        // Going back can fail too, such as for a file changed while
        // testing a commit: then nothing has moved.
        if let Err(error) = moved.and_then(|()| self.bisect_reset()) {
            let _ = self.remove_worktree_unchecked(path, true);
            return Err(error);
        }
        Ok(())
    }

    /// Removes the worktree at `path` that Bonsai made to bisect in, with
    /// its bisect, unless something there would be lost: changed or new
    /// files, or commits made there that no branch or tag has.
    ///
    /// # Errors
    /// When the worktree has such work, saying what, or Git fails.
    pub fn remove_bisect_worktree(&self, path: &Path) -> Result<()> {
        let git = self.git();
        let there = |args: &[&str]| -> Result<String> {
            Ok(git.run(&git.command(args).cwd(path))?.stdout_lossy())
        };
        let changed = there(&["status", "--porcelain", "-z", "--untracked-files=normal"])?;
        let mut changed_names: Vec<&str> = Vec::new();
        let mut records = changed.split('\0');
        while let Some(record) = records.next() {
            if let Some(name) = record.get(3..).filter(|name| !name.is_empty()) {
                changed_names.push(name);
            }
            // A rename or copy is followed by its old name, with no status.
            if record.starts_with(['R', 'C'])
                || record.get(1..2).is_some_and(|y| y == "R" || y == "C")
            {
                records.next();
            }
        }
        let changed = changed_names;
        if !changed.is_empty() {
            let shown = changed
                .iter()
                .take(3)
                .copied()
                .collect::<Vec<_>>()
                .join(", ");
            let more = changed.len().saturating_sub(3);
            return Err(Error::Refused(format!(
                "It has changes of its own: {shown}{}. Keep what you need, discard the rest, then try again.",
                if more > 0 {
                    format!(" and {more} more")
                } else {
                    String::new()
                }
            )));
        }
        // The commits the bisect tests are in its own refs, or where it
        // started, even when no branch has them.
        let mut keep = vec![
            "rev-list".to_owned(),
            "--max-count=1".to_owned(),
            "HEAD".to_owned(),
            "--not".to_owned(),
            "--glob=refs/bisect/*".to_owned(),
            "--branches".to_owned(),
            "--tags".to_owned(),
            "--remotes".to_owned(),
        ];
        if let Ok(start) = there(&[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "BISECT_START",
        ]) && let Ok(start) = std::fs::read_to_string(start.trim())
            && start.trim().len() >= 40
            && start.trim().chars().all(|c| c.is_ascii_hexdigit())
        {
            keep.push(start.trim().to_owned());
        }
        let keep: Vec<&str> = keep.iter().map(String::as_str).collect();
        let unsaved = there(&keep)?;
        if !unsaved.trim().is_empty() {
            return Err(Error::Refused(
                "It has commits no branch has. Make a branch for them there, then try again."
                    .to_owned(),
            ));
        }
        // Checked above; `--force` also lets Git remove one with
        // submodules, which it refuses otherwise.
        git.run(
            &git.command([
                OsString::from("worktree"),
                "remove".into(),
                "--force".into(),
                path.as_os_str().to_owned(),
            ])
            .cwd(self.root()),
        )?;
        Ok(())
    }

    /// For a worktree Bonsai made to bisect in: the worktree it was moved
    /// from, which removing this one goes through.
    #[must_use]
    pub fn bisect_worktree_home(&self) -> Option<PathBuf> {
        let bytes = std::fs::read(self.git_dir().join(BISECT_WORKTREE_MARKER)).ok()?;
        let home = PathBuf::from(String::from_utf8_lossy(&bytes).into_owned());
        if home.exists() {
            return Some(home);
        }
        // Moved or renamed since: the main worktree will do.
        self.worktrees()
            .ok()?
            .into_iter()
            .filter(|worktree| worktree.locked.as_deref() != Some(crate::TEST_WORKTREE_REASON))
            .map(|worktree| worktree.path)
            .find(|path| path != self.root() && path.exists())
    }
}

#[cfg(test)]
mod quoting_tests {
    use super::unquote_names;

    #[test]
    fn reads_shell_quoted_names() {
        assert_eq!(unquote_names(""), Vec::<String>::new());
        assert_eq!(
            unquote_names(" 'src/a b.rs' 'it'\\''s'\n"),
            ["src/a b.rs", "it's"]
        );
    }
}

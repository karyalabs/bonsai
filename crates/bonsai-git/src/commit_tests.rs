//! Test Every Commit: runs a command (a build, tests, a linter) on each
//! commit of a range, one after another, in a worktree of its own, so a
//! branch can be checked commit by commit before it's pushed and every
//! commit builds for whoever bisects later. Results are kept per file tree
//! and command, so a commit that was only reworded or rebased without
//! changes isn't tested again.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sha1::Digest as _;

use crate::{CancelToken, Error, Oid, Repository, Result};

/// A commit to test, oldest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestCommit {
    pub oid: Oid,
    /// Its file tree: commits with the same tree pass or fail alike.
    pub tree: Oid,
    pub summary: String,
}

/// How a command did on a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestOutcome {
    Passed,
    /// The exit code, or `None` when a signal ended it.
    Failed(Option<i32>),
    /// Exit 125: the command says this commit can't be tested, as with
    /// `git bisect run`.
    Skipped,
}

/// A command's result on one commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestResult {
    pub outcome: TestOutcome,
    /// The end of what the command printed.
    pub output: String,
    pub duration: Duration,
    /// Whether it comes from an earlier run on the same files.
    pub cached: bool,
}

/// What happens as commits are tested.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TestEvent {
    /// Checking out the commit at this index and running the command.
    Started(usize),
    Finished(usize, TestResult),
}

/// How a run goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestOptions {
    /// The shell and its flags the command is passed to, such as
    /// `["/bin/zsh", "-l", "-i", "-c"]`.
    pub shell: Vec<OsString>,
    /// Stop after the first commit that fails.
    pub stop_at_failure: bool,
    /// Test commits again even when an earlier run has a result.
    pub retest: bool,
}

/// Numbers each run's output file, unique within this process.
static RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How much of the end of a command's output is kept.
const OUTPUT_BYTES: u64 = 16 * 1024;

/// The most commits one run lists.
pub const MOST_COMMITS: usize = 500;

/// The reason the test worktree is locked with, so Git's own prune and
/// Bonsai's worktree list know it.
pub const TEST_WORKTREE_REASON: &str = "Bonsai tests commits here";

impl Repository {
    /// The commits in `base..head`, oldest first, at most [`MOST_COMMITS`]
    /// (the newest ones when there are more).
    ///
    /// # Errors
    /// When either isn't a commit.
    pub fn commits_to_test(&self, base: &str, head: &str) -> Result<Vec<TestCommit>> {
        let git = self.git();
        for revision in [base, head] {
            if revision.is_empty() || revision.starts_with('-') {
                return Err(Error::Refused(format!("“{revision}” isn't a commit.")));
            }
        }
        let output = git.run(
            &git.command([
                "log".to_owned(),
                format!("--max-count={MOST_COMMITS}"),
                "--format=%H %T %s".to_owned(),
                "--end-of-options".to_owned(),
                format!("{base}..{head}"),
                "--".to_owned(),
            ])
            .cwd(self.root()),
        )?;
        let mut commits: Vec<TestCommit> = output
            .stdout_lossy()
            .lines()
            .filter_map(|line| {
                let mut parts = line.splitn(3, ' ');
                Some(TestCommit {
                    oid: Oid::new(parts.next()?),
                    tree: Oid::new(parts.next()?),
                    summary: parts.next().unwrap_or_default().to_owned(),
                })
            })
            .collect();
        commits.reverse();
        Ok(commits)
    }

    /// What a branch's commits are usually tested against: the branch it
    /// tracks, unless that's where it already is, then the remote's
    /// default branch. `None` when there's neither.
    #[must_use]
    pub fn default_test_base(&self) -> Option<String> {
        let git = self.git();
        let read = |args: &[&str]| {
            git.run_unchecked(&git.command(args).cwd(self.root()))
                .ok()
                .filter(|output| output.status.success())
                .map(|output| output.stdout_lossy().trim().to_owned())
                .filter(|text| !text.is_empty())
        };
        let head = read(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])?;
        let upstream = read(&[
            "rev-parse",
            "--abbrev-ref",
            "--verify",
            "--quiet",
            "@{upstream}",
        ]);
        if let Some(upstream) = upstream
            && read(&[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{upstream}^{{commit}}"),
            ])
            .is_some_and(|tip| tip != head)
        {
            return Some(upstream);
        }
        let remote = read(&["remote"])?;
        let remote = remote
            .lines()
            .find(|name| *name == "origin")
            .or_else(|| remote.lines().next())?
            .to_owned();
        read(&[
            "symbolic-ref",
            "--quiet",
            "--short",
            &format!("refs/remotes/{remote}/HEAD"),
        ])
    }

    /// Where commits are tested: a worktree in Bonsai's part of the Git
    /// folder, kept between runs so build output can be reused.
    #[must_use]
    pub fn test_worktree_path(&self) -> PathBuf {
        self.common_dir().join("bonsai").join("test-worktree")
    }

    /// Earlier results of `command` for `commits`, by index.
    #[must_use]
    pub fn cached_test_results(
        &self,
        command: &str,
        commits: &[TestCommit],
    ) -> Vec<Option<TestResult>> {
        commits
            .iter()
            .map(|commit| self.read_cached(command, &commit.tree))
            .collect()
    }

    /// Runs `command` on each of `commits` in turn, in the test worktree,
    /// reporting through `report`. Each commit is checked out there with
    /// untracked files cleaned away (ignored ones, like build output,
    /// stay) and its submodules updated; `$BONSAI_COMMIT` holds its hash.
    /// Exit 0 passes, 125 skips, anything else fails.
    ///
    /// # Errors
    /// When the worktree can't be set up or a commit checked out, or the
    /// run is cancelled.
    pub fn test_commits(
        &self,
        commits: &[TestCommit],
        command: &str,
        options: &TestOptions,
        report: &dyn Fn(TestEvent),
        cancel: &CancelToken,
    ) -> Result<()> {
        if command.trim().is_empty() {
            return Err(Error::Refused("Enter a command to run.".to_owned()));
        }
        let mut worktree = None;
        for (index, commit) in commits.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if !options.retest
                && let Some(result) = self.read_cached(command, &commit.tree)
            {
                let failed = matches!(result.outcome, TestOutcome::Failed(_));
                report(TestEvent::Finished(index, result));
                if failed && options.stop_at_failure {
                    return Ok(());
                }
                continue;
            }
            report(TestEvent::Started(index));
            let path = match &worktree {
                Some(path) => path,
                None => worktree.insert(self.prepare_test_worktree()?),
            };
            self.check_out_for_test(path, &commit.oid, cancel)?;
            let result = run_test(path, self.root(), command, &commit.oid, options, cancel)?;
            self.write_cached(command, &commit.tree, &result);
            let failed = matches!(result.outcome, TestOutcome::Failed(_));
            report(TestEvent::Finished(index, result));
            if failed && options.stop_at_failure {
                break;
            }
        }
        Ok(())
    }

    /// Removes the test worktree and the results kept for it.
    ///
    /// # Errors
    /// When Git can't remove it.
    pub fn remove_test_worktree(&self) -> Result<()> {
        let path = self.test_worktree_path();
        if self.test_worktree_registered(&path)? {
            let git = self.git();
            git.run(
                &git.command([
                    OsString::from("worktree"),
                    "remove".into(),
                    "--force".into(),
                    "--force".into(),
                    path.clone().into_os_string(),
                ])
                .cwd(self.root()),
            )?;
        }
        let _ = std::fs::remove_dir_all(&path);
        let _ = std::fs::remove_dir_all(self.results_dir());
        Ok(())
    }

    fn test_worktree_registered(&self, path: &Path) -> Result<bool> {
        let wanted = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        Ok(self.worktrees()?.iter().any(|worktree| {
            std::fs::canonicalize(&worktree.path).unwrap_or_else(|_| worktree.path.clone())
                == wanted
        }))
    }

    /// The test worktree, made if it isn't there yet, or again if its
    /// folder was deleted.
    fn prepare_test_worktree(&self) -> Result<PathBuf> {
        let path = self.test_worktree_path();
        if path.join(".git").exists() && self.test_worktree_registered(&path)? {
            return Ok(path);
        }
        let git = self.git();
        // A folder deleted by hand leaves Git's record of it behind.
        git.run(&git.command(["worktree", "prune"]).cwd(self.root()))?;
        let _ = std::fs::remove_dir_all(&path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| Error::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        git.run(
            &git.command([
                OsString::from("worktree"),
                "add".into(),
                "--detach".into(),
                "--no-checkout".into(),
                path.clone().into_os_string(),
                "HEAD".into(),
            ])
            .cwd(self.root()),
        )?;
        git.run(
            &git.command([
                OsString::from("worktree"),
                "lock".into(),
                "--reason".into(),
                TEST_WORKTREE_REASON.into(),
                path.clone().into_os_string(),
            ])
            .cwd(self.root()),
        )?;
        Ok(path)
    }

    fn check_out_for_test(&self, path: &Path, commit: &Oid, cancel: &CancelToken) -> Result<()> {
        let git = self.git();
        let run = |args: &[&str]| {
            git.run(&git.command(args).cwd(path).cancel(cancel.clone()))
                .map(|_| ())
        };
        run(&[
            "checkout",
            "--quiet",
            "--force",
            "--detach",
            commit.as_str(),
        ])?;
        // Leftovers of the last commit's files; build output stays.
        run(&["clean", "-fdq"])?;
        if path.join(".gitmodules").exists() {
            run(&["submodule", "update", "--init", "--recursive", "--quiet"])?;
        }
        Ok(())
    }

    fn results_dir(&self) -> PathBuf {
        self.common_dir().join("bonsai").join("test-results")
    }

    fn result_path(&self, command: &str, tree: &Oid) -> PathBuf {
        let mut hasher = sha1::Sha1::new();
        hasher.update(command.as_bytes());
        let hash = hasher
            .finalize()
            .iter()
            .take(8)
            .fold(String::new(), |mut hash, byte| {
                let _ = write!(hash, "{byte:02x}");
                hash
            });
        self.results_dir().join(hash).join(tree.as_str())
    }

    fn read_cached(&self, command: &str, tree: &Oid) -> Option<TestResult> {
        let text = std::fs::read_to_string(self.result_path(command, tree)).ok()?;
        let (head, output) = text.split_once('\n').unwrap_or((&text, ""));
        let mut fields = head.split(' ');
        let outcome = match fields.next()? {
            "passed" => TestOutcome::Passed,
            "skipped" => TestOutcome::Skipped,
            "failed" => TestOutcome::Failed(fields.next()?.parse().ok()),
            _ => return None,
        };
        let millis: u64 = fields.next_back()?.parse().ok()?;
        Some(TestResult {
            outcome,
            output: output.to_owned(),
            duration: Duration::from_millis(millis),
            cached: true,
        })
    }

    fn write_cached(&self, command: &str, tree: &Oid, result: &TestResult) {
        let path = self.result_path(command, tree);
        let head = match result.outcome {
            TestOutcome::Passed => "passed".to_owned(),
            TestOutcome::Skipped => "skipped".to_owned(),
            TestOutcome::Failed(code) => {
                format!(
                    "failed {}",
                    code.map_or("-".to_owned(), |code| code.to_string())
                )
            }
        };
        let millis = u64::try_from(result.duration.as_millis()).unwrap_or(u64::MAX);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // Only a cache: a failed write means testing again next time.
        let _ = std::fs::write(&path, format!("{head} {millis}\n{}", result.output));
    }
}

/// Runs `command` once in `dir` and waits for it, or kills it and its
/// children when cancelled.
fn run_test(
    dir: &Path,
    repository: &Path,
    command: &str,
    commit: &Oid,
    options: &TestOptions,
    cancel: &CancelToken,
) -> Result<TestResult> {
    let (program, flags) = options
        .shell
        .split_first()
        .ok_or_else(|| Error::Refused("No shell to run the command with.".to_owned()))?;
    // Output goes to a file: a pipe left open by something the command
    // starts in the background would keep a reader waiting.
    let run = RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let log_path = std::env::temp_dir().join(format!(
        "bonsai-test-{}-{run}-{}.log",
        std::process::id(),
        commit.as_str()
    ));
    let io = |source| Error::Io {
        path: log_path.clone(),
        source,
    };
    let log = std::fs::File::create(&log_path).map_err(io)?;
    let log_err = log.try_clone().map_err(io)?;
    let mut process = std::process::Command::new(program);
    process
        .args(flags)
        .arg(command)
        .current_dir(dir)
        .env("BONSAI_COMMIT", commit.as_str())
        .env("BONSAI_REPOSITORY", repository)
        .stdin(std::process::Stdio::null())
        .stdout(log)
        .stderr(log_err);
    // Started from a hook, Bonsai would pass these on, and the command's
    // own Git would work on the wrong repository.
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_PREFIX",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
    ] {
        process.env_remove(name);
    }
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut process, 0);
    let started = Instant::now();
    let mut child = process.spawn().map_err(Error::Spawn)?;
    let status = loop {
        if cancel.is_cancelled() {
            crate::runner::kill_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&log_path);
            return Err(Error::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(source) => return Err(io(source)),
        }
    };
    let duration = started.elapsed();
    let output = read_tail(&log_path);
    let _ = std::fs::remove_file(&log_path);
    let outcome = match status.code() {
        Some(0) => TestOutcome::Passed,
        Some(125) => TestOutcome::Skipped,
        code => TestOutcome::Failed(code),
    };
    Ok(TestResult {
        outcome,
        output,
        duration,
        cached: false,
    })
}

/// The last [`OUTPUT_BYTES`] of the file at `path`, from a line start.
fn read_tail(path: &Path) -> String {
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let length = file.metadata().map_or(0, |meta| meta.len());
    let start = length.saturating_sub(OUTPUT_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut bytes = Vec::new();
    let _ = file.read_to_end(&mut bytes);
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if start > 0
        && let Some((_, rest)) = text.split_once('\n')
    {
        return rest.to_owned();
    }
    text
}

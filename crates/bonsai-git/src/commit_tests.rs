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

use crate::rerere_learn::with_config;
use crate::{CancelToken, Error, Git, Oid, Repository, Result};

/// A commit to test.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestCommit {
    pub oid: Oid,
    /// Its file tree: commits with the same tree pass or fail alike.
    pub tree: Oid,
    pub summary: String,
}

/// The commits of a range, oldest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestRange {
    /// At most [`MOST_COMMITS`]: the newest, when there are more.
    pub commits: Vec<TestCommit>,
    /// How many the range has in all.
    pub total: usize,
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
    /// Git couldn't check the commit out; the output says why.
    NotCheckedOut,
}

/// A command's result on one commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestResult {
    pub outcome: TestOutcome,
    /// The end of what the command printed, without colour codes.
    pub output: String,
    pub duration: Duration,
    /// Whether it comes from an earlier run on the same files.
    pub cached: bool,
}

impl TestResult {
    fn stops(&self) -> bool {
        matches!(
            self.outcome,
            TestOutcome::Failed(_) | TestOutcome::NotCheckedOut
        )
    }
}

/// What happens as commits are tested, by index into the commits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TestEvent {
    /// Checking out the commit and running the command.
    Started(usize),
    /// The end of what the command has printed so far.
    Output(usize, String),
    Finished(usize, TestResult),
}

/// How a run goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestOptions {
    /// The shell and its flags the command is passed to, such as
    /// `["/bin/zsh", "-l", "-i", "-c"]`.
    pub shell: Vec<OsString>,
    /// Where the test worktree lives; see [`Repository::test_worktree_in`].
    pub worktree: PathBuf,
    /// Stop after the first commit that fails.
    pub stop_at_failure: bool,
    /// Test commits again even when an earlier run has a result.
    pub retest: bool,
    /// Delete ignored files too, such as build output, before each commit.
    pub clean_build: bool,
}

/// How much of the end of a command's output is kept.
const OUTPUT_BYTES: u64 = 16 * 1024;

/// How often output is passed on while a command runs.
const OUTPUT_EVERY: Duration = Duration::from_millis(500);

/// Numbers each run's output file, unique within this process.
static RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The most commits one run lists.
pub const MOST_COMMITS: usize = 500;

/// The reason the test worktree is locked with, so Git's own prune leaves
/// it alone and Bonsai's worktree list knows it.
pub const TEST_WORKTREE_REASON: &str = "Bonsai tests commits here";

/// How the test worktree's folder name starts, so its record under
/// `worktrees/` is easy to tell apart.
pub const TEST_WORKTREE_PREFIX: &str = "bonsai-test-";

/// Exit codes that say the command couldn't run at all (not found, not
/// executable): not worth remembering against the files.
const COULD_NOT_RUN: [i32; 2] = [126, 127];

impl Repository {
    /// The commits in `base..head`, oldest first, children after parents.
    /// With `first_parent`, a merge counts as one commit, without what it
    /// brought in.
    ///
    /// # Errors
    /// When either isn't a commit.
    pub fn commits_to_test(&self, base: &str, head: &str, first_parent: bool) -> Result<TestRange> {
        let git = self.git();
        for revision in [base, head] {
            if revision.trim().is_empty() || revision.starts_with('-') {
                return Err(Error::Refused(format!("“{revision}” isn't a commit.")));
            }
            let found = git.run_unchecked(
                &git.command([
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--end-of-options",
                    &format!("{revision}^{{commit}}"),
                ])
                .cwd(self.root()),
            )?;
            if !found.status.success() {
                if revision == head && head == "HEAD" {
                    return Err(Error::Refused("This branch has no commits yet.".to_owned()));
                }
                return Err(Error::Refused(format!("“{revision}” isn't a commit here.")));
            }
        }
        let range = format!("{base}..{head}");
        let mut args = vec![
            "log".to_owned(),
            "--no-show-signature".to_owned(),
            "--no-color".to_owned(),
            "--encoding=UTF-8".to_owned(),
            "--topo-order".to_owned(),
            format!("--max-count={MOST_COMMITS}"),
            "--format=%H %T %s".to_owned(),
        ];
        let mut count = vec!["rev-list".to_owned(), "--count".to_owned()];
        if first_parent {
            args.push("--first-parent".to_owned());
            count.push("--first-parent".to_owned());
        }
        for list in [&mut args, &mut count] {
            list.extend([
                "--end-of-options".to_owned(),
                range.clone(),
                "--".to_owned(),
            ]);
        }
        let output = git.run(&git.command(args).cwd(self.root()))?;
        let mut commits: Vec<TestCommit> = output
            .stdout_lossy()
            .lines()
            .filter_map(|line| {
                let mut parts = line.splitn(3, ' ');
                let oid = parts.next().filter(|oid| is_hex(oid))?;
                let tree = parts.next().filter(|tree| is_hex(tree))?;
                Some(TestCommit {
                    oid: Oid::new(oid),
                    tree: Oid::new(tree),
                    summary: parts.next().unwrap_or_default().to_owned(),
                })
            })
            .collect();
        commits.reverse();
        let total = git
            .run(&git.command(count).cwd(self.root()))?
            .stdout_lossy()
            .trim()
            .parse()
            .unwrap_or(commits.len());
        Ok(TestRange { commits, total })
    }

    /// What a branch's commits are usually tested against: the branch it
    /// tracks, when that's behind it, else the remote's default branch.
    /// `None` when there's neither.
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
        let ok = |args: &[&str]| {
            git.run_unchecked(&git.command(args).cwd(self.root()))
                .is_ok_and(|output| output.status.success())
        };
        let head = read(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])?;
        // Behind HEAD, and not where HEAD is: after a rebase the old
        // upstream would bring in everything since the old fork point.
        let usable = |base: &str| {
            read(&[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{base}^{{commit}}"),
            ])
            .is_some_and(|tip| tip != head)
                && ok(&["merge-base", "--is-ancestor", base, "HEAD"])
        };
        if let Some(upstream) = read(&[
            "rev-parse",
            "--abbrev-ref",
            "--verify",
            "--quiet",
            "@{upstream}",
        ]) && usable(&upstream)
        {
            return Some(upstream);
        }
        let remotes = read(&["remote"])?;
        let remote = remotes
            .lines()
            .find(|name| *name == "origin")
            .or_else(|| remotes.lines().next())?
            .to_owned();
        let named = read(&[
            "symbolic-ref",
            "--quiet",
            "--short",
            &format!("refs/remotes/{remote}/HEAD"),
        ]);
        named
            .into_iter()
            .chain(["main", "master"].map(|name| format!("{remote}/{name}")))
            .find(|base| {
                read(&[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{base}^{{commit}}"),
                ])
                .is_some()
            })
    }

    /// Where this repository's test worktree goes under `cache`, a folder
    /// outside the repository: inside it, tools that look in parent
    /// folders (Node's `node_modules`, `.env`, toolchain files) would find
    /// the repository's own.
    #[must_use]
    pub fn test_worktree_in(&self, cache: &Path) -> PathBuf {
        let common = self.common_dir();
        let common = common.canonicalize().unwrap_or(common);
        let name = self
            .root()
            .file_name()
            .map_or_else(|| "repository".into(), |name| name.to_string_lossy());
        cache
            .join(short_hash(common.as_os_str().as_encoded_bytes()))
            .join(format!("{TEST_WORKTREE_PREFIX}{name}"))
    }

    /// Earlier results of `command` for `commits`, by index.
    #[must_use]
    pub fn cached_test_results(
        &self,
        command: &str,
        shell: &[OsString],
        commits: &[TestCommit],
    ) -> Vec<Option<TestResult>> {
        commits
            .iter()
            .map(|commit| self.read_cached(command, shell, &commit.tree))
            .collect()
    }

    /// Runs `command` on each of `commits` in turn, in the test worktree,
    /// reporting through `report`. Each commit is checked out there with
    /// untracked files cleaned away (ignored ones, like build output, stay
    /// unless `clean_build`) and its submodules updated; `$BONSAI_COMMIT`
    /// holds its hash. Exit 0 passes, 125 skips, anything else fails. Git
    /// hooks don't run there.
    ///
    /// # Errors
    /// When another run is testing this repository's commits, the worktree
    /// can't be set up, or the run is cancelled.
    pub fn test_commits(
        &self,
        commits: &[TestCommit],
        command: &str,
        options: &TestOptions,
        report: &dyn Fn(TestEvent),
        cancel: &CancelToken,
    ) -> Result<()> {
        let command = command.trim();
        if command.is_empty() {
            return Err(Error::Refused("Enter a command to run.".to_owned()));
        }
        let _claim = RunLock::claim(&self.bonsai_dir().join("test.lock"))?;
        let mut worktree: Option<(PathBuf, Git)> = None;
        for (index, commit) in commits.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if !options.retest
                && let Some(result) = self.read_cached(command, &options.shell, &commit.tree)
            {
                let stops = result.stops();
                report(TestEvent::Finished(index, result));
                if stops && options.stop_at_failure {
                    return Ok(());
                }
                continue;
            }
            report(TestEvent::Started(index));
            let (path, git) = match &worktree {
                Some(prepared) => prepared,
                None => worktree.insert(self.prepare_test_worktree(&options.worktree)?),
            };
            let started = Instant::now();
            let result = match check_out(git, path, &commit.oid, options.clean_build, cancel) {
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(error) => TestResult {
                    outcome: TestOutcome::NotCheckedOut,
                    output: error.to_string(),
                    duration: started.elapsed(),
                    cached: false,
                },
                Ok(()) => {
                    let shown = |tail| report(TestEvent::Output(index, tail));
                    let result =
                        run_test(path, self.root(), command, commit, options, &shown, cancel)?;
                    if remembered(result.outcome) {
                        self.write_cached(command, &options.shell, &commit.tree, &result);
                    }
                    result
                }
            };
            let stops = result.stops();
            report(TestEvent::Finished(index, result));
            if stops && options.stop_at_failure {
                break;
            }
        }
        Ok(())
    }

    /// Removes the test worktree at `path` and every result kept.
    ///
    /// # Errors
    /// When a run is testing commits, or Git can't remove it.
    pub fn remove_test_worktree(&self, path: &Path) -> Result<()> {
        let _claim = RunLock::claim(&self.bonsai_dir().join("test.lock"))?;
        let path = &real_path(path);
        if let Some(admin) = self.test_worktree_admin(path) {
            let git = self.git();
            let removed = git.run_unchecked(
                &git.command([
                    OsString::from("worktree"),
                    "remove".into(),
                    "--force".into(),
                    "--force".into(),
                    path.as_os_str().to_owned(),
                ])
                .cwd(self.root()),
            )?;
            // Its folder was already gone: forget it by hand.
            if !removed.status.success() {
                let _ = std::fs::remove_dir_all(admin);
            }
        }
        let _ = std::fs::remove_dir_all(path);
        let _ = std::fs::remove_dir_all(self.results_dir());
        Ok(())
    }

    fn bonsai_dir(&self) -> PathBuf {
        self.common_dir().join("bonsai")
    }

    /// Git's record of the test worktree at `path` (its folder under
    /// `worktrees/`), when Git has one: found by where its `gitdir` points,
    /// symbolic links and relative paths resolved.
    fn test_worktree_admin(&self, path: &Path) -> Option<PathBuf> {
        let wanted = real_path(&path.join(".git"));
        let entries = std::fs::read_dir(self.common_dir().join("worktrees")).ok()?;
        entries.flatten().map(|entry| entry.path()).find(|admin| {
            std::fs::read_to_string(admin.join("gitdir")).is_ok_and(|gitdir| {
                let gitdir = Path::new(gitdir.trim());
                real_path(&admin.join(gitdir)) == wanted
            })
        })
    }

    /// The test worktree, made if it isn't there yet, or again if its
    /// folder was deleted, with Git set up to run no hooks there.
    fn prepare_test_worktree(&self, path: &Path) -> Result<(PathBuf, Git)> {
        let hooks = self.bonsai_dir().join("no-hooks");
        std::fs::create_dir_all(&hooks).map_err(|source| Error::Io {
            path: hooks.clone(),
            source,
        })?;
        let git = with_config(
            self.git().clone(),
            &[
                ("core.hooksPath", hooks.into_os_string()),
                ("core.fsmonitor", "false".into()),
                ("advice.detachedHead", "false".into()),
            ],
        );
        // Git records the real path; a symbolic link in the cache path
        // (/var on macOS) would otherwise hide the record next time.
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| Error::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let path = &real_path(path);
        let admin = self.test_worktree_admin(path);
        if admin.is_none() || !path.join(".git").is_file() {
            if let Some(admin) = admin {
                // Its folder was deleted: Git keeps a locked one's record.
                let _ = std::fs::remove_dir_all(admin);
            }
            let _ = std::fs::remove_dir_all(path);
            git.run(
                &git.command([
                    OsString::from("worktree"),
                    "add".into(),
                    "--detach".into(),
                    "--no-checkout".into(),
                    path.as_os_str().to_owned(),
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
                    path.as_os_str().to_owned(),
                ])
                .cwd(self.root()),
            )?;
        }
        let admin = git
            .run(&git.command(["rev-parse", "--absolute-git-dir"]).cwd(path))?
            .stdout_lossy()
            .trim()
            .to_owned();
        // A cancelled checkout leaves Git's lock behind.
        let _ = std::fs::remove_file(Path::new(&admin).join("index.lock"));
        // A new worktree takes on a sparse checkout's patterns: test every
        // file the commit has. Its own config only: the repository's
        // already has worktree config on, or it wouldn't be sparse here.
        if Path::new(&admin).join("info/sparse-checkout").exists() {
            let _ = git.run_unchecked(
                &git.command(["config", "--worktree", "core.sparseCheckout", "false"])
                    .cwd(path),
            );
            let _ = std::fs::remove_file(Path::new(&admin).join("info/sparse-checkout"));
        }
        Ok((path.clone(), git))
    }

    fn results_dir(&self) -> PathBuf {
        self.bonsai_dir().join("test-results")
    }

    fn result_path(&self, command: &str, shell: &[OsString], tree: &Oid) -> PathBuf {
        let mut key = Vec::new();
        for part in shell {
            key.extend_from_slice(part.as_encoded_bytes());
            key.push(0);
        }
        key.extend_from_slice(command.trim().as_bytes());
        self.results_dir()
            .join(short_hash(&key))
            .join(tree.as_str())
    }

    fn read_cached(&self, command: &str, shell: &[OsString], tree: &Oid) -> Option<TestResult> {
        let text = std::fs::read_to_string(self.result_path(command, shell, tree)).ok()?;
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

    fn write_cached(&self, command: &str, shell: &[OsString], tree: &Oid, result: &TestResult) {
        let path = self.result_path(command, shell, tree);
        let head = match result.outcome {
            TestOutcome::Passed => "passed".to_owned(),
            TestOutcome::Skipped => "skipped".to_owned(),
            TestOutcome::Failed(code) => {
                format!(
                    "failed {}",
                    code.map_or("-".to_owned(), |code| code.to_string())
                )
            }
            TestOutcome::NotCheckedOut => return,
        };
        let millis = u64::try_from(result.duration.as_millis()).unwrap_or(u64::MAX);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // Only a cache: a failed write means testing again next time.
        let _ = std::fs::write(&path, format!("{head} {millis}\n{}", result.output));
    }
}

/// Whether a result says something about the files, so it's worth keeping
/// for the next run: not a command that couldn't start, nor one a signal
/// ended.
fn remembered(outcome: TestOutcome) -> bool {
    match outcome {
        TestOutcome::Passed | TestOutcome::Skipped => true,
        TestOutcome::Failed(Some(code)) => !COULD_NOT_RUN.contains(&code),
        TestOutcome::Failed(None) | TestOutcome::NotCheckedOut => false,
    }
}

fn is_hex(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn short_hash(bytes: &[u8]) -> String {
    let mut hasher = sha1::Sha1::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .take(8)
        .fold(String::new(), |mut hash, byte| {
            let _ = write!(hash, "{byte:02x}");
            hash
        })
}

/// Checks `commit` out in the test worktree at `path`, clean.
fn check_out(
    git: &Git,
    path: &Path,
    commit: &Oid,
    clean_build: bool,
    cancel: &CancelToken,
) -> Result<()> {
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
    // Leftovers of the last commit, nested repositories too; build output
    // stays unless asked.
    run(&["clean", if clean_build { "-ffdqx" } else { "-ffdq" }])?;
    if path.join(".gitmodules").exists() {
        // The submodules the repository set up (not every one listed),
        // cloned into the test copy the first time.
        run(&["submodule", "update", "--recursive", "--force", "--quiet"])?;
        run(&[
            "submodule",
            "foreach",
            "--recursive",
            "--quiet",
            if clean_build {
                "git clean -ffdqx"
            } else {
                "git clean -ffdq"
            },
        ])?;
    }
    Ok(())
}

/// Runs `command` once in `dir` and waits for it, passing on the end of
/// its output now and then, or kills it and its children when cancelled.
fn run_test(
    dir: &Path,
    repository: &Path,
    command: &str,
    commit: &TestCommit,
    options: &TestOptions,
    output: &dyn Fn(String),
    cancel: &CancelToken,
) -> Result<TestResult> {
    let (program, flags) = options
        .shell
        .split_first()
        .ok_or_else(|| Error::Refused("No shell to run the command with.".to_owned()))?;
    // Output goes to a file: a pipe left open by something the command
    // starts in the background would keep a reader waiting.
    let run = RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let log = LogFile(std::env::temp_dir().join(format!(
        "bonsai-test-{}-{run}-{}.log",
        std::process::id(),
        commit.oid.as_str()
    )));
    let io = |source| Error::Io {
        path: log.0.clone(),
        source,
    };
    let file = std::fs::File::create_new(&log.0).map_err(io)?;
    let file_err = file.try_clone().map_err(io)?;
    let mut process = std::process::Command::new(program);
    process
        .args(flags)
        .arg(command)
        .current_dir(dir)
        .env("BONSAI_COMMIT", commit.oid.as_str())
        .env("BONSAI_REPOSITORY", repository)
        .stdin(std::process::Stdio::null())
        .stdout(file)
        .stderr(file_err);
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
    // Its own process group, so a cancel stops what it started too.
    crate::runner::shell_process_group(&mut process);
    let started = Instant::now();
    let mut child = process.spawn().map_err(Error::Spawn)?;
    let mut shown = Instant::now();
    let mut last_size = 0;
    let status = loop {
        if cancel.is_cancelled() {
            crate::runner::kill_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(source) => {
                crate::runner::kill_group(child.id());
                let _ = child.kill();
                return Err(io(source));
            }
        }
        if shown.elapsed() >= OUTPUT_EVERY {
            shown = Instant::now();
            let size = std::fs::metadata(&log.0).map_or(0, |meta| meta.len());
            if size != last_size {
                last_size = size;
                output(read_tail(&log.0));
            }
        }
    };
    let duration = started.elapsed();
    // Servers or watchers it left running would stay in the worktree
    // through the next checkout.
    crate::runner::kill_group(child.id());
    let text = read_tail(&log.0);
    let outcome = match status.code() {
        Some(0) => TestOutcome::Passed,
        Some(125) => TestOutcome::Skipped,
        code => TestOutcome::Failed(code),
    };
    Ok(TestResult {
        outcome,
        output: text,
        duration,
        cached: false,
    })
}

/// A command's output file, deleted when done with.
struct LogFile(PathBuf);

impl Drop for LogFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The last [`OUTPUT_BYTES`] of the file at `path`, from a line start,
/// without terminal colour codes, and with lines redrawn by `\r` (progress
/// bars) showing only their last state.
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
    let text = String::from_utf8_lossy(&bytes);
    let text = if start > 0 {
        text.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        without_shell_noise(&text)
    };
    plain_text(text)
}

/// `text` without the two lines an interactive bash with no terminal
/// prints first, every time (the process group number varies).
#[must_use]
pub fn without_shell_noise(text: &str) -> &str {
    let mut text = text;
    if let Some((line, rest)) = text.split_once('\n')
        && line.starts_with("bash: cannot set terminal process group (")
    {
        text = rest;
    }
    text.strip_prefix("bash: no job control in this shell\n")
        .unwrap_or(text)
}

/// `text` without ANSI escape sequences, each line as a terminal would
/// leave it after `\r`.
#[must_use]
pub fn plain_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let line = line.trim_end_matches('\r');
        let line = line.rsplit('\r').next().unwrap_or(line);
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '\u{1b}' {
                out.push(c);
                continue;
            }
            match chars.peek() {
                // CSI: parameters, then a final byte from @ to ~.
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC (titles, links): up to BEL or ESC \.
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {
                    chars.next();
                }
            }
        }
    }
    out
}

/// One run at a time per repository, across windows and processes: an
/// exclusive lock on a file, which the system lets go of when the process
/// ends however it ends. The file itself stays.
struct RunLock(std::fs::File);

impl RunLock {
    fn claim(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| Error::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let io = |source| Error::Io {
            path: path.to_path_buf(),
            source,
        };
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .map_err(io)?;
        match file.try_lock() {
            Ok(()) => Ok(Self(file)),
            Err(std::fs::TryLockError::WouldBlock) => Err(Error::Refused(
                "Bonsai is already testing commits in this repository.".to_owned(),
            )),
            Err(std::fs::TryLockError::Error(source)) => Err(io(source)),
        }
    }
}

impl Drop for RunLock {
    /// Closing the file isn't enough: a command another thread is starting
    /// holds a copy of it for a moment, and the lock with it.
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// `path` with symbolic links resolved, as far as it exists.
fn real_path(path: &Path) -> PathBuf {
    if let Ok(real) = path.canonicalize() {
        return real;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
            real_path(parent).join(name)
        }
        _ => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::plain_text;

    #[test]
    fn drops_what_bash_says_without_a_terminal() {
        let text = "bash: cannot set terminal process group (4182): Inappropriate ioctl for device\nbash: no job control in this shell\nok\n";
        assert_eq!(super::without_shell_noise(text), "ok\n");
        assert_eq!(super::without_shell_noise("bash: x\nok"), "bash: x\nok");
    }

    #[test]
    fn strips_colours_and_redrawn_lines() {
        assert_eq!(
            plain_text("\u{1b}[1;31merror\u{1b}[0m: no\nbuild 10%\rbuild 50%\rbuild done\n"),
            "error: no\nbuild done\n"
        );
        assert_eq!(plain_text("\u{1b}]0;title\u{7}hi"), "hi");
    }

    #[test]
    fn a_finished_run_lets_go_of_its_lock_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock");
        let lock = super::RunLock::claim(&path).unwrap();
        assert!(super::RunLock::claim(&path).is_err());
        // What a command started at that moment has, until it runs.
        let copy = lock.0.try_clone().unwrap();
        drop(lock);
        assert!(super::RunLock::claim(&path).is_ok());
        drop(copy);
    }
}

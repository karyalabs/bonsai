//! What a repository has that no remote does, as of the last time its
//! remote branches were updated: commits on no remote branch, stashes, and
//! changes not yet committed in any of its worktrees. What a lost laptop
//! or a wiped disk would take with it. Nothing goes over the network.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{CancelToken, Error, Repository, Result};

/// How many branches get their own count; the rest are counted as
/// unchecked. Most recently committed first.
const BRANCHES_CHECKED: usize = 200;

/// A command taking longer than this, such as `status` on a slow disk, is
/// stopped.
const COMMAND_LIMIT: Duration = Duration::from_secs(60);

/// Where a branch would be pushed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Upstream {
    /// It has none set.
    None,
    Tracking,
    /// Its remote branch was deleted, as after a merged pull request.
    Gone,
}

/// A local branch with commits no remote branch has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnpushedBranch {
    pub name: String,
    /// Commits on it that are on no remote branch.
    pub commits: usize,
    pub upstream: Upstream,
}

/// A worktree's own work: what's checked out on no branch, and changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorktreeWork {
    pub path: PathBuf,
    /// Commits on a detached HEAD that no branch, tag or remote has.
    pub detached: usize,
    /// Tracked files with changes, staged or not.
    pub changed: usize,
    /// New files or folders Git doesn't track yet, and doesn't ignore.
    pub untracked: usize,
    /// Why it couldn't be checked, such as a slow disk.
    pub error: Option<String>,
}

impl WorktreeWork {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.detached == 0 && self.changed == 0 && self.untracked == 0 && self.error.is_none()
    }
}

/// What's only in this repository.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OnlyHere {
    /// Whether it has a remote somewhere else; one that's a folder or a
    /// bundle on this computer doesn't count.
    pub has_remote: bool,
    /// Remotes that are folders or bundles on this computer.
    pub local_remotes: Vec<String>,
    /// Remotes elsewhere with no remote branches here, as in a bare or
    /// mirror clone, so what they have can't be told.
    pub unfetched: Vec<String>,
    /// Branches with commits no remote has, on the remotes elsewhere.
    pub branches: Vec<UnpushedBranch>,
    /// Branches past the ones checked.
    pub unchecked: usize,
    /// Commits only tags point to, past those on branches.
    pub tagged: usize,
    pub stashes: usize,
    /// Worktrees with changes or commits on no branch.
    pub worktrees: Vec<WorktreeWork>,
    /// Seconds since the Unix epoch when its remote branches were last
    /// updated, by a fetch or a push, if ever.
    pub last_update: Option<i64>,
}

impl OnlyHere {
    /// Whether nothing was found only here.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.has_remote
            && self.unfetched.is_empty()
            && self.branches.is_empty()
            && self.unchecked == 0
            && self.tagged == 0
            && self.stashes == 0
            && self.worktrees.is_empty()
    }
}

/// Whether a remote's URL is a folder or bundle on this computer.
#[must_use]
pub fn is_local_url(url: &str) -> bool {
    let url = url.trim();
    if url.starts_with("file://") {
        return true;
    }
    if url.contains("://") {
        return false;
    }
    // `host:path` is SSH, unless a slash comes before the colon.
    match url.find(':') {
        Some(colon) => url[..colon].contains('/'),
        None => true,
    }
}

fn modified_secs(path: &Path) -> Option<i64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_secs()).ok()
}

/// The time of the last entry in each reflog under `dir`, the newest of
/// them: a reflog's file changes whenever Git expires it, but its entries
/// keep their times.
fn newest_reflog_entry(dir: &Path) -> Option<i64> {
    let mut newest = None;
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                pending.push(path);
            } else if let Ok(text) = std::fs::read_to_string(&path) {
                let time = text.lines().last().and_then(|line| {
                    let (_, after) = line.split_once("> ")?;
                    after.split_whitespace().next()?.parse().ok()
                });
                newest = newest.max(time);
            }
        }
    }
    newest
}

/// The newest change to any file under `dir`.
fn newest_under(dir: &Path) -> Option<i64> {
    let mut newest = None;
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                pending.push(path);
            } else {
                newest = newest.max(modified_secs(&path));
            }
        }
    }
    newest
}

/// When `FETCH_HEAD` in `git_dir` was written by a fetch that got
/// something: a failed fetch leaves it empty.
fn fetch_head_time(git_dir: &Path) -> Option<i64> {
    let file = git_dir.join("FETCH_HEAD");
    std::fs::metadata(&file)
        .ok()
        .filter(|metadata| metadata.len() > 0)?;
    modified_secs(&file)
}

fn count(text: &str) -> Result<usize> {
    text.trim()
        .parse()
        .map_err(|_| Error::Refused(format!("Git gave a count Bonsai can't read: {text}")))
}

impl Repository {
    /// What this repository has that none of its remotes elsewhere do,
    /// judged by the remote branches it last fetched or pushed to.
    ///
    /// # Errors
    /// When Git can't read the repository, a command takes too long, or
    /// it's cancelled.
    pub fn only_here(&self, cancel: Option<&CancelToken>) -> Result<OnlyHere> {
        let git = self.git().without_log();
        // A file monitor would start a daemon for every repository read.
        let command_in = |dir: &Path, args: &[&str]| {
            let mut full = vec!["-c", "core.fsmonitor=false"];
            full.extend_from_slice(args);
            let command = git
                .command(full)
                .cwd(dir)
                .env("GIT_NO_LAZY_FETCH", "1")
                .timeout(COMMAND_LIMIT);
            match cancel {
                Some(token) => command.cancel(token.clone()),
                None => command,
            }
        };
        let command = |args: &[&str]| command_in(self.root(), args);
        let cancelled = || cancel.is_some_and(CancelToken::is_cancelled);
        let mut found = OnlyHere::default();

        // Remote branches count only for remotes elsewhere.
        let urls = git
            .run_unchecked(&command(&["config", "--get-regexp", r"^remote\..*\.url$"]))?
            .stdout_lossy();
        let mut elsewhere: Vec<String> = Vec::new();
        for line in urls.lines() {
            let Some((key, url)) = line.split_once(' ') else {
                continue;
            };
            let Some(name) = key
                .strip_prefix("remote.")
                .and_then(|key| key.strip_suffix(".url"))
            else {
                continue;
            };
            if is_local_url(url) {
                found.local_remotes.push(name.to_owned());
            } else if !elsewhere.iter().any(|known| known == name) {
                elsewhere.push(name.to_owned());
            }
        }
        found.has_remote = !elsewhere.is_empty();
        // A remote with no remote branches here, as in a bare or mirror
        // clone, says nothing about what it has.
        let mut fetched: Vec<String> = Vec::new();
        for name in &elsewhere {
            let any = git
                .run(&command(&[
                    "for-each-ref",
                    "--count=1",
                    "--format=x",
                    &format!("refs/remotes/{name}/"),
                ]))?
                .stdout_lossy();
            if any.trim().is_empty() {
                found.unfetched.push(name.clone());
            } else {
                fetched.push(name.clone());
            }
        }
        let not_elsewhere: Vec<String> = fetched
            .iter()
            .map(|name| format!("--remotes={name}"))
            .collect();
        let with_not = |args: &[&str]| -> Vec<String> {
            let mut full: Vec<String> = args.iter().map(|&arg| arg.to_owned()).collect();
            full.push("--not".to_owned());
            full.extend(not_elsewhere.iter().cloned());
            full.push("--".to_owned());
            full
        };
        let run_count = |args: Vec<String>| -> Result<usize> {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            count(&git.run(&command(&args))?.stdout_lossy())
        };

        // With nothing elsewhere, all history is only here; no need to
        // walk it branch by branch.
        let counted = !fetched.is_empty();
        if counted && run_count(with_not(&["rev-list", "--count", "--branches"]))? > 0 {
            let refs = git
                .run(&command(&[
                    "for-each-ref",
                    "--sort=-committerdate",
                    "--format=%(refname)%00%(upstream)%00%(upstream:track)",
                    "refs/heads",
                ]))?
                .stdout_lossy();
            let branches: Vec<Vec<&str>> = refs
                .lines()
                .map(|line| line.split('\0').collect())
                .filter(|fields: &Vec<&str>| fields.len() == 3)
                .collect();
            found.unchecked = branches.len().saturating_sub(BRANCHES_CHECKED);
            for fields in branches.iter().take(BRANCHES_CHECKED) {
                if cancelled() {
                    return Err(Error::Cancelled);
                }
                let (name, upstream, track) = (fields[0], fields[1], fields[2]);
                let commits = run_count(with_not(&["rev-list", "--count", name]))?;
                if commits > 0 {
                    found.branches.push(UnpushedBranch {
                        name: name.strip_prefix("refs/heads/").unwrap_or(name).to_owned(),
                        commits,
                        upstream: if upstream.is_empty() {
                            Upstream::None
                        } else if track.contains("gone") {
                            Upstream::Gone
                        } else {
                            Upstream::Tracking
                        },
                    });
                }
            }
            found
                .branches
                .sort_by(|a, b| b.commits.cmp(&a.commits).then_with(|| a.name.cmp(&b.name)));
        }
        if counted {
            let mut args = with_not(&["rev-list", "--count", "--tags"]);
            args.insert(args.len() - 1, "--branches".to_owned());
            found.tagged = run_count(args)?;
        }

        if git
            .run_unchecked(&command(&["rev-parse", "-q", "--verify", "refs/stash"]))?
            .status
            .success()
        {
            // At least the stash itself, even with its reflog gone.
            found.stashes = run_count(vec![
                "rev-list".into(),
                "--walk-reflogs".into(),
                "--count".into(),
                "refs/stash".into(),
                "--".into(),
            ])?
            .max(1);
        }

        // Every worktree's changes, and commits checked out on no branch.
        let listed = git
            .run(&command(&["worktree", "list", "--porcelain"]))?
            .stdout_lossy();
        let common = self.common_dir();
        for block in listed.split("\n\n") {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            let mut path = None;
            let mut head = None;
            let (mut detached, mut bare, mut prunable) = (false, false, false);
            for line in block.lines() {
                if let Some(rest) = line.strip_prefix("worktree ") {
                    path = Some(PathBuf::from(rest));
                } else if let Some(rest) = line.strip_prefix("HEAD ") {
                    head = Some(rest.to_owned());
                } else if line == "detached" {
                    detached = true;
                } else if line == "bare" {
                    bare = true;
                } else if line.starts_with("prunable") {
                    prunable = true;
                }
            }
            let Some(path) = path.filter(|path| !bare && !prunable && path.exists()) else {
                continue;
            };
            // A stale path another repository now uses isn't this one's.
            let Ok(dirs) = git.run(&command_in(
                &path,
                &[
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-common-dir",
                    "--absolute-git-dir",
                ],
            )) else {
                continue;
            };
            let dirs = dirs.stdout_lossy();
            let mut dirs = dirs.lines().map(PathBuf::from);
            let (Some(its_common), Some(git_dir)) = (dirs.next(), dirs.next()) else {
                continue;
            };
            let same = |a: &Path, b: &Path| {
                std::fs::canonicalize(a)
                    .ok()
                    .zip(std::fs::canonicalize(b).ok())
                    .is_some_and(|(a, b)| a == b)
            };
            if !same(&its_common, &common) {
                continue;
            }
            found.last_update = found.last_update.max(fetch_head_time(&git_dir));
            let mut work = WorktreeWork {
                path: path.clone(),
                ..WorktreeWork::default()
            };
            let checked = (|| -> Result<()> {
                if detached && let Some(head) = &head {
                    let mut args = with_not(&["rev-list", "--count", head]);
                    let end = args.len() - 1;
                    args.splice(end..end, ["--branches".to_owned(), "--tags".to_owned()]);
                    work.detached = run_count(args)?;
                }
                let status = git.run(&command_in(
                    &path,
                    &["status", "--porcelain=v1", "-z", "--no-renames"],
                ))?;
                for record in status.stdout_lossy().split('\0') {
                    match record.get(..2) {
                        Some("??") => work.untracked += 1,
                        Some(_) => work.changed += 1,
                        None => {}
                    }
                }
                Ok(())
            })();
            match checked {
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(error) => {
                    work.error = Some(
                        error
                            .to_string()
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .to_owned(),
                    );
                }
                Ok(()) => {}
            }
            if !work.is_empty() {
                found.worktrees.push(work);
            }
        }
        found.last_update = found.last_update.max(fetch_head_time(&common));
        for name in &fetched {
            found.last_update = found
                .last_update
                .max(newest_under(&common.join("refs/remotes").join(name)))
                .max(newest_reflog_entry(
                    &common.join("logs/refs/remotes").join(name),
                ));
        }
        Ok(found)
    }
}

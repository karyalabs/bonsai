//! What a repository has that no remote does, as of its last fetch:
//! commits on no remote branch, stashes, and changes not yet committed.
//! What a lost laptop or a wiped disk would take with it.

use crate::{CancelToken, Error, Repository, Result};

/// How many branches are checked; the rest are counted as unchecked.
const BRANCHES_CHECKED: usize = 200;

/// A local branch with commits no remote branch has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnpushedBranch {
    pub name: String,
    /// Commits on it that are on no remote branch.
    pub commits: usize,
    /// Whether it has no upstream to push to yet.
    pub no_upstream: bool,
}

/// What's only in this repository.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OnlyHere {
    /// Whether it has any remote at all.
    pub has_remote: bool,
    pub branches: Vec<UnpushedBranch>,
    /// Branches past the ones checked.
    pub unchecked: usize,
    pub stashes: usize,
    /// Tracked files with changes, staged or not.
    pub changed: usize,
    /// New files Git doesn't track yet, and doesn't ignore.
    pub untracked: usize,
    /// Seconds since the Unix epoch of its last fetch, if any.
    pub last_fetch: Option<i64>,
}

impl OnlyHere {
    /// Whether everything here is also on a remote.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.has_remote
            && self.branches.is_empty()
            && self.unchecked == 0
            && self.stashes == 0
            && self.changed == 0
            && self.untracked == 0
    }

    /// Commits in all, counting one on two branches twice.
    #[must_use]
    pub fn commits(&self) -> usize {
        self.branches.iter().map(|branch| branch.commits).sum()
    }
}

impl Repository {
    /// What this repository has that none of its remotes do, judged by the
    /// remote branches it last fetched; nothing goes over the network.
    ///
    /// # Errors
    /// When Git can't read the repository, or it's cancelled.
    pub fn only_here(&self, cancel: Option<&CancelToken>) -> Result<OnlyHere> {
        let git = self.git().without_log();
        let command = |args: &[&str]| {
            let command = git
                .command(args)
                .cwd(self.root())
                .env("GIT_NO_LAZY_FETCH", "1");
            match cancel {
                Some(token) => command.cancel(token.clone()),
                None => command,
            }
        };
        let cancelled = || cancel.is_some_and(CancelToken::is_cancelled);
        let mut found = OnlyHere {
            has_remote: !git
                .run(&command(&["remote"]))?
                .stdout_lossy()
                .trim()
                .is_empty(),
            ..OnlyHere::default()
        };
        let refs = git
            .run(&command(&[
                "for-each-ref",
                "--format=%(refname)%00%(upstream)",
                "refs/heads",
            ]))?
            .stdout_lossy();
        let branches: Vec<(&str, &str)> = refs
            .lines()
            .filter_map(|line| line.split_once('\0'))
            .collect();
        found.unchecked = branches.len().saturating_sub(BRANCHES_CHECKED);
        for (name, upstream) in branches.into_iter().take(BRANCHES_CHECKED) {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            let count = git
                .run(&command(&[
                    "rev-list",
                    "--count",
                    name,
                    "--not",
                    "--remotes",
                    "--",
                ]))?
                .stdout_lossy()
                .trim()
                .parse()
                .unwrap_or(0);
            if count > 0 {
                found.branches.push(UnpushedBranch {
                    name: name.strip_prefix("refs/heads/").unwrap_or(name).to_owned(),
                    commits: count,
                    no_upstream: upstream.is_empty(),
                });
            }
        }
        found
            .branches
            .sort_by(|a, b| b.commits.cmp(&a.commits).then_with(|| a.name.cmp(&b.name)));
        found.stashes = git
            .run_unchecked(&command(&[
                "rev-list",
                "--walk-reflogs",
                "--count",
                "refs/stash",
                "--",
            ]))?
            .stdout_lossy()
            .trim()
            .parse()
            .unwrap_or(0);
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let status = git.run(&command(&[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=normal",
            "--ignore-submodules=dirty",
        ]))?;
        let text = status.stdout_lossy();
        let mut records = text.split('\0');
        while let Some(record) = records.next() {
            let Some(code) = record.get(..2) else {
                continue;
            };
            if code == "??" {
                found.untracked += 1;
            } else {
                found.changed += 1;
                // A rename's record is followed by its old path.
                if code.contains('R') || code.contains('C') {
                    records.next();
                }
            }
        }
        found.last_fetch = [self.git_dir().to_path_buf(), self.common_dir()]
            .iter()
            .filter_map(|dir| {
                let modified = std::fs::metadata(dir.join("FETCH_HEAD"))
                    .ok()?
                    .modified()
                    .ok()?;
                let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
                i64::try_from(since.as_secs()).ok()
            })
            .max();
        Ok(found)
    }
}

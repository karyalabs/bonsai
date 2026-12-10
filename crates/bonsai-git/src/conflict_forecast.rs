//! Conflict Forecast: which branches would conflict when they land on the
//! main branch, and which would conflict with each other, from trial
//! merges that move no branch and touch no file.

use std::collections::HashSet;

use crate::{
    CancelToken, Error, Repository, Result, merge_preview::TrialMerge,
    scratch_objects::ScratchObjects,
};

/// The first Git whose `merge-tree` can merge without a work tree.
pub const FORECAST_SINCE: crate::GitVersion = crate::GitVersion::new(2, 38, 0);

/// How one trial merge went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Forecast {
    Clean,
    /// The files it would conflict in.
    Conflicts(Vec<String>),
    /// Git couldn't tell, such as for unrelated histories or a file a
    /// partial clone doesn't have; why, in Git's words.
    Unknown(String),
}

/// A branch not yet merged into the main branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForecastBranch {
    pub name: String,
    /// Commits it has that the main branch doesn't, and the other way,
    /// when Git could count them.
    pub ahead: Option<usize>,
    pub behind: Option<usize>,
    /// Merging it into the main branch.
    pub onto_trunk: Forecast,
}

/// Two branches that each merge cleanly into the main branch, but conflict
/// once both have: landing the second means resolving these files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForecastPair {
    /// Indices into [`ConflictForecast::branches`].
    pub first: usize,
    pub second: usize,
    pub files: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictForecast {
    /// What the branches were checked against.
    pub trunk: String,
    /// The most recently changed branches, first first.
    pub branches: Vec<ForecastBranch>,
    pub pairs: Vec<ForecastPair>,
    /// Pairs Git couldn't check.
    pub pairs_unknown: usize,
    /// Unmerged branches left out past the limit.
    pub more: usize,
}

/// How far a forecast has got: trial merges done, of how many so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForecastProgress {
    pub done: usize,
    pub total: usize,
}

/// The paths a branch changes, with every folder above them (but not the
/// top level), so a file and a folder of the same name, or a folder one
/// branch moves while another adds to it, count as touching each other.
fn touched<'a>(paths: impl Iterator<Item = std::borrow::Cow<'a, str>>) -> HashSet<String> {
    let mut touched = HashSet::new();
    for path in paths {
        let mut folder = path.as_ref();
        while let Some((parent, _)) = folder.rsplit_once('/') {
            if !touched.insert(parent.to_owned()) {
                break;
            }
            folder = parent;
        }
        touched.insert(path.into_owned());
    }
    touched
}

/// Git's reason a command failed: the first line it printed.
fn reason(record: &crate::CommandRecord) -> String {
    record
        .stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Git couldn't merge these.")
        .trim_start_matches("fatal: ")
        .to_owned()
}

impl Repository {
    /// Trial-merges each of the `limit` most recently changed local
    /// branches not yet in `trunk` into it. Then, for each two that merge
    /// cleanly and change some of the same files, merges the second into
    /// `trunk` with the first merged, which is what landing both would
    /// meet. `skip` is the main branch's own name, left out when `trunk`
    /// is its upstream. Nothing is written to the repository.
    ///
    /// # Errors
    /// With Git older than 2.38, when `trunk` isn't a commit, when
    /// cancelled, or when Git can't run.
    pub fn conflict_forecast(
        &self,
        trunk: &str,
        skip: &str,
        limit: usize,
        progress: &dyn Fn(ForecastProgress),
        cancel: &CancelToken,
    ) -> Result<ConflictForecast> {
        let git = self.git().without_log();
        if git.version() < FORECAST_SINCE {
            return Err(Error::GitTooOld {
                found: git.version(),
                required: FORECAST_SINCE,
            });
        }
        let resolved = git.run(
            &git.command([
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{trunk}^{{commit}}"),
            ])
            .cwd(self.root()),
        )?;
        let trunk_oid = resolved.stdout_lossy().trim().to_owned();
        let listed = git.run(
            &git.command([
                "for-each-ref",
                "--sort=-committerdate",
                &format!("--no-merged={trunk_oid}"),
                "--format=%(objectname) %(refname)",
                "refs/heads/",
            ])
            .cwd(self.root()),
        )?;
        // Each branch's tip, read once so a branch moving meanwhile
        // can't mix two states.
        let names: Vec<(String, String)> = listed
            .stdout_lossy()
            .lines()
            .filter_map(|line| line.split_once(" refs/heads/"))
            .filter(|(_, name)| *name != skip)
            .map(|(oid, name)| (oid.to_owned(), name.to_owned()))
            .collect();
        let more = names.len().saturating_sub(limit);
        let names: Vec<(String, String)> = names.into_iter().take(limit).collect();
        let scratch = ScratchObjects::new(self, &git)?;
        let check = || {
            if cancel.is_cancelled() {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };
        let mut done = 0;
        let mut total = names.len();
        progress(ForecastProgress { done, total });
        let mut branches = Vec::new();
        // Each branch's merged tree, when it merges cleanly, and the files
        // it changes (`None` when Git couldn't list them).
        let mut merged: Vec<Option<String>> = Vec::new();
        let mut changed: Vec<Option<HashSet<String>>> = Vec::new();
        let mut tips = Vec::new();
        for (head, name) in names {
            check()?;
            let onto_trunk =
                match self.trial_merge(&git, &scratch, &trunk_oid, &head, Some(cancel))? {
                    TrialMerge::Clean(tree) => {
                        merged.push(Some(tree));
                        Forecast::Clean
                    }
                    TrialMerge::Conflicts(files) => {
                        merged.push(None);
                        Forecast::Conflicts(files)
                    }
                    TrialMerge::Failed(record) => {
                        merged.push(None);
                        Forecast::Unknown(reason(&record))
                    }
                };
            let range = format!("{trunk_oid}...{head}");
            let counts = git.run_unchecked(
                &git.command(["rev-list", "--left-right", "--count", &range])
                    .cancel(cancel.clone())
                    .cwd(self.root()),
            )?;
            let counts: Vec<usize> = if counts.status.success() {
                counts
                    .stdout_lossy()
                    .split_whitespace()
                    .filter_map(|n| n.parse().ok())
                    .collect()
            } else {
                Vec::new()
            };
            let paths = git.run_unchecked(
                &git.command(["diff", "--name-only", "--no-renames", "-z", &range])
                    .env("GIT_NO_LAZY_FETCH", "1")
                    .cancel(cancel.clone())
                    .cwd(self.root()),
            )?;
            changed.push(paths.status.success().then(|| {
                touched(
                    paths
                        .stdout
                        .split(|&b| b == 0)
                        .filter(|path| !path.is_empty())
                        .map(String::from_utf8_lossy),
                )
            }));
            tips.push(head);
            branches.push(ForecastBranch {
                name,
                behind: counts.first().copied(),
                ahead: counts.get(1).copied(),
                onto_trunk,
            });
            done += 1;
            progress(ForecastProgress { done, total });
        }
        // Pairs that both merge cleanly and touch a file or folder in
        // common.
        let mut candidates = Vec::new();
        for first in 0..branches.len() {
            for second in first + 1..branches.len() {
                let overlap = match (&changed[first], &changed[second]) {
                    (Some(a), Some(b)) => a.iter().any(|path| b.contains(path)),
                    _ => true,
                };
                if let (Some(tree), Some(_)) = (&merged[first], &merged[second])
                    && overlap
                {
                    candidates.push((first, second, tree.clone()));
                }
            }
        }
        total += candidates.len();
        progress(ForecastProgress { done, total });
        // Main with the first branch merged, as a commit in the scratch
        // store, made on first use.
        // `None` until made, `Some(None)` when Git couldn't make it.
        let mut landed: Vec<Option<Option<String>>> = vec![None; branches.len()];
        let mut pairs = Vec::new();
        let mut pairs_unknown = 0;
        for (first, second, tree) in candidates {
            check()?;
            if landed[first].is_none() {
                let commit = git.run_unchecked(
                    &scratch
                        .apply(git.command([
                            "commit-tree",
                            "--no-gpg-sign",
                            &tree,
                            "-p",
                            &trunk_oid,
                            "-p",
                            &tips[first],
                            "-m",
                            "Conflict Forecast",
                        ]))
                        .env("GIT_AUTHOR_NAME", "Bonsai")
                        .env("GIT_AUTHOR_EMAIL", "bonsai@localhost")
                        .env("GIT_COMMITTER_NAME", "Bonsai")
                        .env("GIT_COMMITTER_EMAIL", "bonsai@localhost")
                        .cancel(cancel.clone())
                        .cwd(self.root()),
                )?;
                landed[first] = Some(
                    commit
                        .status
                        .success()
                        .then(|| commit.stdout_lossy().trim().to_owned()),
                );
            }
            let result = match landed[first].clone().flatten() {
                Some(base) => {
                    Some(self.trial_merge(&git, &scratch, &base, &tips[second], Some(cancel))?)
                }
                None => None,
            };
            match result {
                Some(TrialMerge::Clean(_)) => {}
                Some(TrialMerge::Conflicts(files)) => pairs.push(ForecastPair {
                    first,
                    second,
                    files,
                }),
                Some(TrialMerge::Failed(_)) | None => pairs_unknown += 1,
            }
            done += 1;
            progress(ForecastProgress { done, total });
        }
        Ok(ConflictForecast {
            trunk: trunk.to_owned(),
            branches,
            pairs,
            pairs_unknown,
            more,
        })
    }
}

//! Conflict Forecast: which branches would conflict when they land on the
//! main branch, and which would conflict with each other, from trial
//! merges that move no branch and touch no file.

use crate::{CancelToken, Error, Repository, Result, scratch_objects::ScratchObjects};

/// The first Git whose `merge-tree` can merge without a work tree.
pub const FORECAST_SINCE: crate::GitVersion = crate::GitVersion::new(2, 38, 0);

/// How one trial merge went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Forecast {
    Clean,
    /// The files it would conflict in.
    Conflicts(Vec<String>),
    /// Git couldn't tell, such as for unrelated histories or a commit a
    /// partial clone doesn't have.
    Unknown,
}

/// A branch not yet merged into the main branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForecastBranch {
    pub name: String,
    /// Commits it has that the main branch doesn't, and the other way.
    pub ahead: usize,
    pub behind: usize,
    /// Merging it into the main branch.
    pub onto_trunk: Forecast,
}

/// Two branches whose trial merge conflicts: landing both means resolving
/// these files.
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
    /// Unmerged branches left out past the limit.
    pub more: usize,
}

impl Repository {
    /// Trial-merges each of the `limit` most recently changed local
    /// branches not yet in `trunk` into it, and each two of them into
    /// each other. `skip` is the main branch's own name, left out when
    /// `trunk` is its upstream. Nothing is written to the repository.
    ///
    /// # Errors
    /// With Git older than 2.38, when `trunk` isn't a commit, when
    /// cancelled, or when Git fails to list the branches.
    pub fn conflict_forecast(
        &self,
        trunk: &str,
        skip: &str,
        limit: usize,
        cancel: &CancelToken,
    ) -> Result<ConflictForecast> {
        let git = self.git();
        if git.version() < FORECAST_SINCE {
            return Err(Error::GitTooOld {
                found: git.version(),
                required: FORECAST_SINCE,
            });
        }
        let trunk_commit = format!("{trunk}^{{commit}}");
        let resolved = git.run_unchecked(
            &git.command(["rev-parse", "--verify", "--quiet", &trunk_commit])
                .cwd(self.root()),
        )?;
        if !resolved.status.success() {
            return Err(Error::Failed {
                record: Box::new(resolved.record),
            });
        }
        let trunk_oid = resolved.stdout_lossy().trim().to_owned();
        let listed = git.run(
            &git.command([
                "for-each-ref",
                "--sort=-committerdate",
                &format!("--no-merged={trunk_oid}"),
                "--format=%(refname)",
                "refs/heads/",
            ])
            .cwd(self.root()),
        )?;
        let names: Vec<String> = listed
            .stdout_lossy()
            .lines()
            .filter_map(|line| line.strip_prefix("refs/heads/"))
            .filter(|name| *name != skip)
            .map(str::to_owned)
            .collect();
        let more = names.len().saturating_sub(limit);
        let scratch = ScratchObjects::new(self, git)?;
        let check = || {
            if cancel.is_cancelled() {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };
        let trial = |base: &str, head: &str| match self.trial_conflicts(&scratch, base, head) {
            Ok(files) if files.is_empty() => Forecast::Clean,
            Ok(files) => Forecast::Conflicts(files),
            Err(_) => Forecast::Unknown,
        };
        let mut branches = Vec::new();
        for name in names.into_iter().take(limit) {
            check()?;
            let head = format!("refs/heads/{name}");
            let onto_trunk = trial(&trunk_oid, &head);
            let counts = git.run_unchecked(
                &git.command([
                    "rev-list",
                    "--left-right",
                    "--count",
                    &format!("{trunk_oid}...{head}"),
                ])
                .env("GIT_NO_LAZY_FETCH", "1")
                .cwd(self.root()),
            )?;
            let counts = counts.stdout_lossy();
            let mut counts = counts.split_whitespace().map(|n| n.parse().unwrap_or(0));
            branches.push(ForecastBranch {
                name,
                behind: counts.next().unwrap_or(0),
                ahead: counts.next().unwrap_or(0),
                onto_trunk,
            });
        }
        let mut pairs = Vec::new();
        for first in 0..branches.len() {
            for second in first + 1..branches.len() {
                check()?;
                if let Forecast::Conflicts(files) = trial(
                    &format!("refs/heads/{}", branches[first].name),
                    &format!("refs/heads/{}", branches[second].name),
                ) {
                    pairs.push(ForecastPair {
                        first,
                        second,
                        files,
                    });
                }
            }
        }
        Ok(ConflictForecast {
            trunk: trunk.to_owned(),
            branches,
            pairs,
            more,
        })
    }
}

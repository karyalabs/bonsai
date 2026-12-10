//! Getting a repository ready to work offline: everything that reading
//! its history, switching branches or building would otherwise fetch from
//! a server, checked and downloaded up front. That is the latest commits,
//! older history a shallow clone left out, file versions a partial clone
//! left on the server, Git LFS files, and submodules not cloned yet.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::SystemTime;

use crate::{CancelToken, Error, Progress, Repository, Result, SubmoduleState};

/// What this repository still needs from a server to work offline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfflineReadiness {
    /// The remotes a fetch would bring new commits from.
    pub remotes: Vec<String>,
    /// When a fetch last ran here, if ever.
    pub last_fetch: Option<SystemTime>,
    /// Whether this is a shallow clone, missing older commits.
    pub shallow: bool,
    /// For a partial clone, the file versions it left on the server.
    pub files: Option<OfflineFiles>,
    /// For a repository that keeps files in Git LFS: how many of the
    /// checked-out commit's LFS files aren't stored here. `None` without
    /// LFS files, or without Git LFS installed (see `lfs_uninstalled`).
    pub lfs_missing: Option<usize>,
    /// Whether the checked-out commit has LFS files, though Git LFS isn't
    /// installed to read them.
    pub lfs_uninstalled: bool,
    /// Submodules that aren't cloned yet.
    pub submodules: Vec<PathBuf>,
}

/// File versions a partial clone left on the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfflineFiles {
    /// Missing from the current branch's history and its upstream's.
    pub branch: usize,
    /// Missing from everything the repository keeps.
    pub all: usize,
    /// False when folders were left on the server too, so their contents
    /// aren't counted yet.
    pub complete: bool,
}

impl OfflineReadiness {
    /// Whether nothing is left to download, apart from new commits.
    #[must_use]
    pub fn ready(&self) -> bool {
        !self.shallow
            && self.files.as_ref().is_none_or(|files| files.all == 0)
            && self.lfs_missing.is_none_or(|missing| missing == 0)
            && !self.lfs_uninstalled
            && self.submodules.is_empty()
    }
}

/// What to download for offline use, in the order it runs. One switch per
/// step, as the dialog shows them.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OfflinePlan {
    /// Fetch every remote first, so what follows covers the latest commits.
    pub fetch: bool,
    /// Fetch the history a shallow clone left out.
    pub full_history: bool,
    /// Download the file versions a partial clone left on the server.
    pub files: Option<OfflineScope>,
    /// Download the checked-out commit's Git LFS files.
    pub lfs: bool,
    /// Clone the submodules that aren't yet, nested ones too.
    pub submodules: bool,
}

/// Whose file versions to download.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfflineScope {
    /// The current branch's history and its upstream's.
    Branch,
    /// Everything the repository keeps. It stays a partial clone.
    All,
}

impl OfflinePlan {
    /// Everything `readiness` says is missing, fetching first.
    #[must_use]
    pub fn everything(readiness: &OfflineReadiness) -> Self {
        Self {
            fetch: !readiness.remotes.is_empty(),
            full_history: readiness.shallow,
            files: readiness
                .files
                .as_ref()
                .filter(|files| files.all > 0)
                .map(|_| OfflineScope::All),
            lfs: readiness.lfs_missing.is_some_and(|missing| missing > 0),
            submodules: !readiness.submodules.is_empty(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl Repository {
    /// What this repository still needs from a server to work offline.
    /// Reads only this computer.
    ///
    /// # Errors
    /// When Git can't read the repository, or it was cancelled.
    pub fn offline_readiness(&self, cancel: Option<CancelToken>) -> Result<OfflineReadiness> {
        let git = self.git();
        let remotes = git
            .run(&git.command(["remote"]).cwd(self.root()))?
            .stdout_lossy()
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        let shallow = self.is_shallow()?;
        let files = match self.missing_files(&[], cancel.clone())? {
            None => None,
            Some(all) => {
                let branch = self.offline_revisions()?;
                let branch = if branch.is_empty() {
                    0
                } else {
                    self.missing_files(&branch, cancel.clone())?
                        .map_or(0, |branch| branch.objects.len())
                };
                Some(OfflineFiles {
                    branch,
                    all: all.objects.len(),
                    complete: all.complete,
                })
            }
        };
        if cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
            return Err(Error::Cancelled);
        }
        let (lfs_missing, lfs_uninstalled) = self.lfs_missing()?;
        let submodules = if self.root().join(".gitmodules").exists() {
            self.submodules()?
                .into_iter()
                .filter(|submodule| submodule.state == SubmoduleState::NotInitialized)
                .map(|submodule| submodule.path)
                .collect()
        } else {
            Vec::new()
        };
        Ok(OfflineReadiness {
            remotes,
            last_fetch: self.last_fetch(),
            shallow,
            files,
            lfs_missing,
            lfs_uninstalled,
            submodules,
        })
    }

    /// Downloads what `plan` names, in order: new commits, then older
    /// history, file versions, Git LFS files and submodules.
    ///
    /// # Errors
    /// When a step fails or is cancelled; the ones before it stay done.
    pub fn prepare_offline(
        &self,
        plan: OfflinePlan,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        let cancelled = || cancel.as_ref().is_some_and(CancelToken::is_cancelled);
        if plan.fetch {
            self.fetch(None, false, progress.clone(), cancel.clone())?;
        }
        if plan.full_history && self.is_shallow()? {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            self.fetch_full_history()?;
        }
        if let Some(scope) = plan.files {
            let revisions = match scope {
                OfflineScope::Branch => self.offline_revisions()?,
                OfflineScope::All => Vec::new(),
            };
            // A new repository has no history yet.
            if scope == OfflineScope::All || !revisions.is_empty() {
                self.download_history(&revisions, progress.clone(), cancel.clone())?;
            }
        }
        if plan.lfs {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            self.require_lfs()?;
            // The checked-out commit's, and those Git LFS counts as
            // recent if set up to; a pull would rewrite the work tree too.
            self.network(
                ["lfs", "fetch"].map(OsString::from).to_vec(),
                None,
                cancel.clone(),
            )?;
        }
        if plan.submodules {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            self.update_submodules(&[])?;
        }
        Ok(())
    }

    /// The current branch and the branch it tracks, as full ref names, or
    /// `HEAD` when detached. Empty in a repository with no commits yet.
    fn offline_revisions(&self) -> Result<Vec<String>> {
        let git = self.git();
        let read = |args: &[&str]| -> Result<Option<String>> {
            let output = git.run_unchecked(&git.command(args).cwd(self.root()))?;
            let text = output.stdout_lossy().trim().to_owned();
            Ok((output.status.success() && !text.is_empty()).then_some(text))
        };
        if read(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])?.is_none() {
            return Ok(Vec::new());
        }
        let mut revisions = vec!["HEAD".to_owned()];
        if let Some(upstream) = read(&[
            "rev-parse",
            "--symbolic-full-name",
            "--verify",
            "--quiet",
            "@{upstream}",
        ])? && read(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{upstream}^{{commit}}"),
        ])?
        .is_some()
        {
            revisions.push(upstream);
        }
        Ok(revisions)
    }

    /// When a fetch last wrote `FETCH_HEAD`, here or in the main worktree.
    fn last_fetch(&self) -> Option<SystemTime> {
        [
            self.git_dir().join("FETCH_HEAD"),
            self.common_dir().join("FETCH_HEAD"),
        ]
        .iter()
        .filter_map(|path| {
            std::fs::metadata(path)
                .and_then(|meta| meta.modified())
                .ok()
        })
        .max()
    }

    /// How many of the checked-out commit's Git LFS files aren't stored
    /// here, and whether it has LFS files though Git LFS isn't installed.
    fn lfs_missing(&self) -> Result<(Option<usize>, bool)> {
        let Some(media) = self.lfs_media_dir()? else {
            return Ok((None, self.has_lfs_attributes()));
        };
        let git = self.git();
        // Without downloading what a partial clone left on the server: a
        // file version Git doesn't have isn't counted until it is.
        let output = git.run_unchecked(
            &git.command(["lfs", "ls-files", "--long"])
                .env("GIT_NO_LAZY_FETCH", "1")
                .cwd(self.root()),
        )?;
        if !output.status.success() {
            // A repository with no commits yet.
            if self.offline_revisions()?.is_empty() {
                return Ok((None, false));
            }
            return Err(Error::Failed {
                record: Box::new(output.record),
            });
        }
        let mut seen = HashSet::new();
        let mut listed = 0;
        let mut missing = 0;
        for line in output.stdout_lossy().lines() {
            let Some(oid) = line.split(' ').next() else {
                continue;
            };
            if oid.len() != 64 || !oid.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                continue;
            }
            listed += 1;
            if seen.insert(oid.to_owned()) && !crate::lfs::object_path(&media, oid).is_file() {
                missing += 1;
            }
        }
        Ok(((listed > 0).then_some(missing), false))
    }

    /// Whether the checked-out files have any `filter=lfs` attribute,
    /// read without Git LFS.
    fn has_lfs_attributes(&self) -> bool {
        let git = self.git();
        git.run_unchecked(
            &git.command([
                "grep",
                "--cached",
                "-q",
                "-I",
                "-F",
                "filter=lfs",
                "--",
                ":(glob)**/.gitattributes",
                ".gitattributes",
            ])
            .env("GIT_NO_LAZY_FETCH", "1")
            .cwd(self.root()),
        )
        .is_ok_and(|output| output.status.success())
    }
}

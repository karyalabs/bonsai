//! Getting a repository ready to work offline: what reading the current
//! branch's history, merging its upstream or building would otherwise
//! fetch from a server, checked and downloaded up front. That is the
//! latest commits, older history a shallow clone left out, file versions a
//! partial clone left on the server, Git LFS files, and submodules not
//! cloned yet.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::{
    CancelToken, CloneProgress, Error, Progress, Repository, Result, SubmoduleState,
    parse_submodule_status,
};

/// What this repository still needs from a server to work offline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfflineReadiness {
    /// The remotes a fetch would bring new commits from: not bundle
    /// files, nor those `git fetch --all` skips.
    pub remotes: Vec<String>,
    /// When a fetch that got something last ran here or in another
    /// worktree, if ever.
    pub last_fetch: Option<SystemTime>,
    /// Whether this is a shallow clone, missing older commits.
    pub shallow: bool,
    /// For a partial clone, the file versions it left on the server.
    pub files: Option<OfflineFiles>,
    /// For a repository that keeps files in Git LFS.
    pub lfs: Option<OfflineLfs>,
    /// Submodules that aren't cloned yet, nested ones too.
    pub submodules: Vec<PathBuf>,
}

/// File versions a partial clone left on the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfflineFiles {
    /// Missing from the current branch's history and its upstream's.
    pub branch: usize,
    /// Missing from everything the repository keeps: every branch, tag,
    /// remote branch and reflog.
    pub all: usize,
    /// False when the counts are only a start: a shallow clone, or one
    /// that left folders on the server too, shows more once those arrive.
    pub complete: bool,
}

/// What Git LFS still needs for the current branch and its upstream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OfflineLfs {
    /// LFS files not stored here, and checked-out files that are still
    /// placeholders (pointer files), which a download then fills in.
    Missing { files: usize, placeholders: usize },
    /// Git LFS couldn't list them, as in a partial clone that hasn't
    /// downloaded the files that point to them yet.
    Unknown,
    /// The checked-out files use Git LFS, which isn't installed.
    NotInstalled,
}

impl OfflineLfs {
    /// Whether a download has something to do.
    #[must_use]
    pub fn needed(&self) -> bool {
        match self {
            Self::Missing {
                files,
                placeholders,
            } => *files > 0 || *placeholders > 0,
            Self::Unknown => true,
            Self::NotInstalled => false,
        }
    }
}

impl OfflineReadiness {
    /// Whether the current branch can be read, switched to and built
    /// without a server, new commits aside.
    #[must_use]
    pub fn ready(&self) -> bool {
        !self.shallow
            && self.files.as_ref().is_none_or(|files| files.branch == 0)
            && self.lfs.as_ref().is_none_or(|lfs| {
                matches!(
                    lfs,
                    OfflineLfs::Missing {
                        files: 0,
                        placeholders: 0
                    }
                )
            })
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
    /// Download the Git LFS files of the current branch and its upstream.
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
    /// What `readiness` says the current branch is missing, fetching first.
    #[must_use]
    pub fn needed(readiness: &OfflineReadiness) -> Self {
        Self {
            fetch: !readiness.remotes.is_empty(),
            full_history: readiness.shallow,
            files: readiness
                .files
                .as_ref()
                .filter(|files| files.branch > 0 || !files.complete)
                .map(|_| OfflineScope::Branch),
            lfs: readiness.lfs.as_ref().is_some_and(OfflineLfs::needed),
            submodules: !readiness.submodules.is_empty(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A step of [`Repository::prepare_offline`] that failed, while the rest
/// went on.
#[derive(Debug)]
pub struct OfflineFailure {
    /// What the step was, such as "Fetch new commits".
    pub step: &'static str,
    pub error: Error,
}

impl Repository {
    /// What this repository still needs from a server to work offline.
    /// Reads only this computer.
    ///
    /// # Errors
    /// When Git can't read the repository, or it was cancelled.
    pub fn offline_readiness(&self, cancel: Option<CancelToken>) -> Result<OfflineReadiness> {
        let remotes = self.fetch_all_remotes_split().1;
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
                    complete: all.complete && !shallow,
                })
            }
        };
        if cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
            return Err(Error::Cancelled);
        }
        let lfs = self.offline_lfs()?;
        let submodules = self.uncloned_submodules()?;
        Ok(OfflineReadiness {
            remotes,
            last_fetch: self.last_fetch(),
            shallow,
            files,
            lfs,
            submodules,
        })
    }

    /// Downloads what `plan` names, in order: new commits, then older
    /// history, file versions, Git LFS files and submodules. A step that
    /// fails doesn't stop the ones after it; a cancel does.
    ///
    /// # Errors
    /// When cancelled. Failed steps come back as the list.
    pub fn prepare_offline(
        &self,
        plan: OfflinePlan,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<Vec<OfflineFailure>> {
        let mut failures = Vec::new();
        let mut step = |name: &'static str, run: &dyn Fn() -> Result<()>| -> Result<()> {
            if cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
                return Err(Error::Cancelled);
            }
            if let Some(progress) = &progress {
                progress(CloneProgress {
                    phase: name.to_owned(),
                    percent: None,
                    done: None,
                    total: None,
                });
            }
            match run() {
                Ok(()) => Ok(()),
                Err(Error::Cancelled) => Err(Error::Cancelled),
                Err(error) => {
                    failures.push(OfflineFailure { step: name, error });
                    Ok(())
                }
            }
        };
        if plan.fetch {
            step("Fetch new commits", &|| {
                self.fetch_servers(progress.clone(), cancel.clone())
            })?;
        }
        if plan.full_history {
            step("Fetch older history", &|| {
                if self.is_shallow()? {
                    self.unshallow(progress.clone(), cancel.clone())?;
                }
                Ok(())
            })?;
        }
        if let Some(scope) = plan.files {
            step("Download file versions", &|| {
                let revisions = match scope {
                    OfflineScope::Branch => self.offline_revisions()?,
                    OfflineScope::All => Vec::new(),
                };
                // A new repository has no history yet.
                if scope == OfflineScope::All || !revisions.is_empty() {
                    self.download_history(&revisions, progress.clone(), cancel.clone())?;
                }
                Ok(())
            })?;
        }
        if plan.lfs {
            step("Download Git LFS files", &|| {
                self.download_lfs(progress.clone(), cancel.clone())
            })?;
        }
        if plan.submodules {
            step("Clone submodules", &|| {
                self.clone_submodules(progress.clone(), cancel.clone())
            })?;
        }
        Ok(failures)
    }

    /// Fetches every remote `fetch --all` would, but not bundle files:
    /// they aren't servers, and one that moved would fail the rest.
    fn fetch_servers(&self, progress: Option<Progress>, cancel: Option<CancelToken>) -> Result<()> {
        let remotes = self.fetch_all_remotes_split().1;
        if remotes.is_empty() {
            return Ok(());
        }
        let mut args: Vec<OsString> = ["fetch", "--progress", "--multiple", "--"]
            .map(OsString::from)
            .to_vec();
        args.extend(remotes.iter().map(OsString::from));
        self.network(args, progress, cancel)
    }

    /// The current branch and the branch it tracks (a full ref name), or
    /// `HEAD` when detached. Empty in a repository with no commits yet.
    fn offline_revisions(&self) -> Result<Vec<String>> {
        if self
            .read_ok(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])?
            .is_none()
        {
            return Ok(Vec::new());
        }
        let mut revisions = vec!["HEAD".to_owned()];
        if let Some(upstream) = self.upstream_ref()? {
            revisions.push(upstream);
        }
        Ok(revisions)
    }

    /// The current branch's upstream, when it still exists here.
    fn upstream_ref(&self) -> Result<Option<String>> {
        let Some(upstream) = self.read_ok(&[
            "rev-parse",
            "--symbolic-full-name",
            "--verify",
            "--quiet",
            "@{upstream}",
        ])?
        else {
            return Ok(None);
        };
        Ok(self
            .read_ok(&[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{upstream}^{{commit}}"),
            ])?
            .map(|_| upstream))
    }

    /// What `args` prints, or `None` when Git says no or prints nothing.
    fn read_ok(&self, args: &[&str]) -> Result<Option<String>> {
        let git = self.git();
        let output = git.run_unchecked(&git.command(args).cwd(self.root()))?;
        let text = output.stdout_lossy().trim().to_owned();
        Ok((output.status.success() && !text.is_empty()).then_some(text))
    }

    /// When a fetch last got something, in any worktree: a failed fetch
    /// leaves `FETCH_HEAD` empty.
    fn last_fetch(&self) -> Option<SystemTime> {
        let common = self.common_dir();
        let mut dirs = vec![self.git_dir().to_path_buf(), common.clone()];
        if let Ok(entries) = std::fs::read_dir(common.join("worktrees")) {
            dirs.extend(entries.flatten().map(|entry| entry.path()));
        }
        dirs.iter()
            .filter_map(|dir| {
                let meta = std::fs::metadata(dir.join("FETCH_HEAD")).ok()?;
                if meta.len() == 0 {
                    return None;
                }
                meta.modified().ok()
            })
            .max()
    }

    /// The LFS files the current branch and its upstream need, read
    /// without downloading anything.
    fn offline_lfs(&self) -> Result<Option<OfflineLfs>> {
        let Some(media) = self.lfs_media_dir()? else {
            return Ok(self
                .has_lfs_attributes()
                .then_some(OfflineLfs::NotInstalled));
        };
        let revisions = self.offline_revisions()?;
        let Some(head) = revisions.first() else {
            return Ok(None);
        };
        let Some(mut wanted) = self.lfs_listed(head)? else {
            return Ok(self.has_lfs_attributes().then_some(OfflineLfs::Unknown));
        };
        for revision in &revisions[1..] {
            match self.lfs_listed(revision)? {
                // Only the checked-out files can be placeholders.
                Some(more) => wanted.extend(more.into_iter().map(|(oid, _)| (oid, false))),
                None => return Ok(Some(OfflineLfs::Unknown)),
            }
        }
        if wanted.is_empty() {
            return Ok(self.has_lfs_attributes().then_some(OfflineLfs::Missing {
                files: 0,
                placeholders: 0,
            }));
        }
        // Placeholders only count where Git LFS fills them in: without
        // its filters, a filled-in file would show as changed.
        let filters = self
            .read_ok(&["config", "--get", "filter.lfs.smudge"])?
            .is_some();
        let mut seen = HashSet::new();
        let mut files = 0;
        let mut placeholders = 0;
        for (oid, placeholder) in wanted {
            if placeholder && filters {
                placeholders += 1;
            }
            if seen.insert(oid.clone()) && !crate::lfs::object_path(&media, &oid).is_file() {
                files += 1;
            }
        }
        Ok(Some(OfflineLfs::Missing {
            files,
            placeholders,
        }))
    }

    /// The LFS files at `revision`, with whether each is a placeholder in
    /// the work tree (meaningful for `HEAD` only). `None` when Git LFS
    /// couldn't read them without downloading.
    fn lfs_listed(&self, revision: &str) -> Result<Option<Vec<(String, bool)>>> {
        let git = self.git();
        // GIT_NO_LAZY_FETCH (Git 2.45+) keeps a partial clone from
        // downloading the files that point to LFS files; it fails instead.
        let output = git.run_unchecked(
            &git.command(["lfs", "ls-files", "--long", revision])
                .env("GIT_NO_LAZY_FETCH", "1")
                .cwd(self.root()),
        )?;
        if !output.status.success() {
            return Ok(None);
        }
        Ok(Some(
            output
                .stdout_lossy()
                .lines()
                .filter_map(|line| {
                    let mut parts = line.splitn(3, ' ');
                    let oid = parts.next()?;
                    let marker = parts.next()?;
                    (oid.len() == 64 && oid.bytes().all(|byte| byte.is_ascii_hexdigit()))
                        .then(|| (oid.to_owned(), marker == "-"))
                })
                .collect(),
        ))
    }

    /// Whether files use Git LFS by their attributes, read without it.
    fn has_lfs_attributes(&self) -> bool {
        let git = self.git();
        let in_tree = git
            .run_unchecked(
                &git.command([
                    "grep",
                    "--cached",
                    "-q",
                    "-I",
                    "-F",
                    "filter=lfs",
                    "--",
                    ".gitattributes",
                    ":(glob)**/.gitattributes",
                ])
                .env("GIT_NO_LAZY_FETCH", "1")
                .cwd(self.root()),
            )
            .is_ok_and(|output| output.status.success());
        in_tree
            || std::fs::read_to_string(self.common_dir().join("info/attributes"))
                .is_ok_and(|text| text.contains("filter=lfs"))
    }

    /// Downloads the LFS files of the current branch and its upstream
    /// from the remote the history comes from, then fills in checked-out
    /// placeholders where Git LFS's filters are set up.
    fn download_lfs(&self, progress: Option<Progress>, cancel: Option<CancelToken>) -> Result<()> {
        self.require_lfs()?;
        let remote = self.history_remote()?;
        let mut args: Vec<OsString> = vec!["lfs".into(), "fetch".into(), remote.into()];
        args.extend(self.offline_revisions()?.into_iter().map(OsString::from));
        let git = self.git();
        let command = crate::sync::with_progress(
            git.command(args)
                .env("GIT_LFS_FORCE_PROGRESS", "1")
                .cwd(self.root()),
            progress,
            cancel.clone(),
        );
        git.run(&command)?;
        if self
            .read_ok(&["config", "--get", "filter.lfs.smudge"])?
            .is_some()
        {
            let mut checkout = git.command(["lfs", "checkout"]).cwd(self.root());
            if let Some(cancel) = cancel {
                checkout = checkout.cancel(cancel);
            }
            git.run(&checkout)?;
        }
        Ok(())
    }

    /// Submodules not cloned yet, at any depth.
    fn uncloned_submodules(&self) -> Result<Vec<PathBuf>> {
        if !self.root().join(".gitmodules").exists() {
            return Ok(Vec::new());
        }
        let git = self.git();
        let output = git.run(
            &git.command(["submodule", "status", "--recursive"])
                .cwd(self.root()),
        )?;
        Ok(parse_submodule_status(&output.stdout_lossy())
            .into_iter()
            .filter(|(_, _, _, state)| *state == SubmoduleState::NotInitialized)
            .map(|(path, ..)| path)
            .collect())
    }

    /// Clones the submodules that aren't yet, and theirs, leaving the
    /// ones already cloned where they are.
    fn clone_submodules(
        &self,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        // A nested one is cloned by its parent's `--recursive`; one whose
        // parent was cloned before is listed by its own path.
        let missing = self.uncloned_submodules()?;
        let top = missing.iter().filter(|path| {
            !missing
                .iter()
                .any(|other| other != *path && path.starts_with(other))
        });
        for path in top {
            let (dir, inner) = self.submodule_parent(path);
            let mut args: Vec<OsString> = [
                "submodule",
                "update",
                "--init",
                "--recursive",
                "--progress",
                "--",
            ]
            .map(OsString::from)
            .to_vec();
            args.push(inner.into_os_string());
            let git = self.git();
            let command = crate::sync::with_progress(
                git.command(args).cwd(&dir),
                progress.clone(),
                cancel.clone(),
            );
            git.run(&command)?;
        }
        Ok(())
    }

    /// The cloned repository that holds the submodule at `path`, and the
    /// submodule's path inside it.
    fn submodule_parent(&self, path: &Path) -> (PathBuf, PathBuf) {
        let mut dir = self.root().to_path_buf();
        let mut rest = path.to_path_buf();
        // Walk down through the submodules that are cloned.
        loop {
            let mut found = None;
            let mut prefix = PathBuf::new();
            for part in rest.components() {
                prefix.push(part);
                if prefix != rest && dir.join(&prefix).join(".git").exists() {
                    found = Some(prefix.clone());
                }
            }
            let Some(prefix) = found else {
                return (dir, rest);
            };
            dir = dir.join(&prefix);
            rest = rest.strip_prefix(&prefix).map_or_default(Path::to_path_buf);
        }
    }
}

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
    /// What `readiness` says the current branch is missing, fetching first
    /// unless a fetch just ran.
    #[must_use]
    pub fn needed(readiness: &OfflineReadiness) -> Self {
        let fetched_just_now = readiness.last_fetch.is_some_and(|at| {
            SystemTime::now()
                .duration_since(at)
                .is_ok_and(|ago| ago < JUST_FETCHED)
        });
        let servers = !readiness.remotes.is_empty();
        Self {
            fetch: servers && !fetched_just_now,
            full_history: readiness.shallow,
            files: readiness
                .files
                .as_ref()
                .filter(|files| files.branch > 0 || !files.complete)
                .map(|_| OfflineScope::Branch),
            // Git LFS downloads from a remote.
            lfs: servers && readiness.lfs.as_ref().is_some_and(OfflineLfs::needed),
            submodules: !readiness.submodules.is_empty(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// How long after a fetch it isn't worth fetching again.
const JUST_FETCHED: std::time::Duration = std::time::Duration::from_secs(120);

/// Git that keeps a partial clone from downloading while it reads:
/// `GIT_NO_LAZY_FETCH` arrived in 2.45.
const NO_LAZY_FETCH_SINCE: crate::GitVersion = crate::GitVersion::new(2, 45, 0);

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
        // Nothing left to download for the branch: listing can't fetch.
        let branch_here = files
            .as_ref()
            .is_none_or(|files| files.branch == 0 && files.complete);
        let lfs = self.offline_lfs(branch_here)?;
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
        // With several, Git doesn't pass --progress on to each remote's
        // fetch; with one, it reports progress.
        let mut args: Vec<OsString> = vec!["fetch".into(), "--progress".into()];
        if remotes.len() > 1 {
            args.push("--multiple".into());
        }
        args.push("--".into());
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
    fn offline_lfs(&self, branch_here: bool) -> Result<Option<OfflineLfs>> {
        let Some(media) = self.lfs_media_dir()? else {
            return Ok(self
                .has_lfs_attributes()
                .then_some(OfflineLfs::NotInstalled));
        };
        let revisions = self.offline_revisions()?;
        let Some(head) = revisions.first() else {
            return Ok(None);
        };
        // Older Git would download the files that point to LFS files to
        // list them, and hang without a connection.
        if !branch_here && self.git().version() < NO_LAZY_FETCH_SINCE {
            return Ok(self.has_lfs_attributes().then_some(OfflineLfs::Unknown));
        }
        let Some(listed) = self.lfs_listed(head)? else {
            return Ok(self.has_lfs_attributes().then_some(OfflineLfs::Unknown));
        };
        let placeholders = self.lfs_placeholders(&listed)?.len();
        let mut wanted: Vec<String> = listed.into_iter().map(|(oid, _)| oid).collect();
        for revision in &revisions[1..] {
            match self.lfs_listed(revision)? {
                Some(more) => wanted.extend(more.into_iter().map(|(oid, _)| oid)),
                None => return Ok(Some(OfflineLfs::Unknown)),
            }
        }
        if wanted.is_empty() {
            return Ok(self.has_lfs_attributes().then_some(OfflineLfs::Missing {
                files: 0,
                placeholders: 0,
            }));
        }
        let mut seen = HashSet::new();
        let files = wanted
            .into_iter()
            .filter(|oid| {
                seen.insert(oid.clone()) && !crate::lfs::object_path(&media, oid).is_file()
            })
            .count();
        Ok(Some(OfflineLfs::Missing {
            files,
            placeholders,
        }))
    }

    /// The LFS files at `revision`, by object and path. `None` when Git
    /// LFS couldn't read them without downloading.
    fn lfs_listed(&self, revision: &str) -> Result<Option<Vec<(String, String)>>> {
        let git = self.git();
        // GIT_NO_LAZY_FETCH keeps a partial clone from downloading the
        // files that point to LFS files; it fails instead.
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
                    let _marker = parts.next()?;
                    let path = parts.next()?;
                    (oid.len() == 64 && oid.bytes().all(|byte| byte.is_ascii_hexdigit()))
                        .then(|| (oid.to_owned(), path.to_owned()))
                })
                .collect(),
        ))
    }

    /// Which of the checked-out `listed` files are still placeholders
    /// (pointer files) that Git LFS would fill in: only where its filters
    /// are set up, since without them a filled-in file shows as changed.
    /// A file deleted, edited, or outside a sparse checkout isn't one.
    fn lfs_placeholders(&self, listed: &[(String, String)]) -> Result<Vec<String>> {
        if self
            .read_ok(&["config", "--get", "filter.lfs.smudge"])?
            .is_none()
        {
            return Ok(Vec::new());
        }
        Ok(listed
            .iter()
            .filter(|(_, path)| is_lfs_pointer(&self.root().join(path)))
            .map(|(_, path)| path.clone())
            .collect())
    }

    /// Whether files use Git LFS by their attributes, read from the work
    /// tree without Git LFS and without downloading.
    fn has_lfs_attributes(&self) -> bool {
        let git = self.git();
        let listed = git
            .run_unchecked(
                &git.command([
                    "ls-files",
                    "-z",
                    "--",
                    ".gitattributes",
                    ":(glob)**/.gitattributes",
                ])
                .cwd(self.root()),
            )
            .map_or_default(|output| output.stdout_lossy());
        listed
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(|path| self.root().join(path))
            .chain([self.common_dir().join("info/attributes")])
            .any(|path| std::fs::read_to_string(path).is_ok_and(|text| text.contains("filter=lfs")))
    }

    /// Downloads the LFS files of the current branch and its upstream
    /// from the remote the history comes from, then fills in the
    /// checked-out placeholders, and only those.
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
        // What did arrive still fills in placeholders.
        let fetched = git.run(&command);
        if matches!(fetched, Err(Error::Cancelled)) {
            return fetched.map(|_| ());
        }
        let listed = self.lfs_listed("HEAD")?.unwrap_or_default();
        let placeholders = self.lfs_placeholders(&listed)?;
        if !placeholders.is_empty() {
            let mut args: Vec<OsString> = vec!["lfs".into(), "checkout".into(), "--".into()];
            args.extend(placeholders.into_iter().map(OsString::from));
            let mut checkout = git.command(args).cwd(self.root());
            if let Some(cancel) = cancel {
                checkout = checkout.cancel(cancel);
            }
            git.run(&checkout)?;
        }
        fetched.map(|_| ())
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
        let optional = self.optional_submodules()?;
        Ok(parse_submodule_status(&output.stdout_lossy())
            .into_iter()
            .filter(|(path, _, _, state)| {
                *state == SubmoduleState::NotInitialized && !optional.contains(path)
            })
            .map(|(path, ..)| path)
            .collect())
    }

    /// Submodules left out on purpose: `update = none` in `.gitmodules`
    /// or here, or `active = false` here.
    fn optional_submodules(&self) -> Result<HashSet<PathBuf>> {
        let git = self.git();
        let read = |args: &[&str]| -> Result<String> {
            Ok(git
                .run_unchecked(&git.command(args).cwd(self.root()))?
                .stdout_lossy())
        };
        let modules = read(&[
            "config",
            "-f",
            ".gitmodules",
            "--get-regexp",
            r"^submodule\..*\.(path|update)$",
        ])?;
        let local = read(&[
            "config",
            "--get-regexp",
            r"^submodule\..*\.(update|active)$",
        ])?;
        let mut paths = std::collections::HashMap::new();
        let mut skipped = HashSet::new();
        for line in modules.lines().chain(local.lines()) {
            let Some((key, value)) = line.split_once(' ') else {
                continue;
            };
            let Some((name, field)) = key
                .strip_prefix("submodule.")
                .and_then(|rest| rest.rsplit_once('.'))
            else {
                continue;
            };
            match field {
                "path" => {
                    paths.insert(name.to_owned(), PathBuf::from(value));
                }
                "update" if value == "none" => {
                    skipped.insert(name.to_owned());
                }
                "active" if value == "false" => {
                    skipped.insert(name.to_owned());
                }
                _ => {}
            }
        }
        Ok(skipped
            .into_iter()
            .filter_map(|name| paths.remove(&name))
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
        let mut failed = Vec::new();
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
            match git.run(&command) {
                Ok(_) => {}
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(error) => failed.push(format!("{}: {error}", path.display())),
            }
        }
        if failed.is_empty() {
            Ok(())
        } else {
            Err(Error::Refused(format!(
                "Some submodules couldn't be cloned.\n{}",
                failed.join("\n")
            )))
        }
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

/// Whether `path` is a Git LFS pointer file rather than the file itself.
fn is_lfs_pointer(path: &Path) -> bool {
    use std::io::Read as _;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() > 1024 {
        return false;
    }
    let mut start = [0; 24];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut start))
        .is_ok_and(|()| start.starts_with(b"version https://git-lfs"))
}

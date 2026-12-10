//! Repositories inside the working tree that aren't submodules: a folder
//! with its own `.git`. `git add` records one as a bare commit id (a
//! gitlink) with no `.gitmodules` entry, so anyone else who clones gets an
//! empty folder. Bonsai keeps them out of staging and offers to add them
//! as submodules instead.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::{Change, ChangeKind, EntryStatus, Error, Repository, Result, Submodule};

/// A repository of its own inside this one's working tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NestedRepository {
    /// Relative to the working tree, without a trailing slash.
    pub path: PathBuf,
    /// Where its own `origin`, or else its first remote, points.
    pub url: Option<String>,
    /// Whether it's staged already, as a commit id with no `.gitmodules`
    /// entry.
    pub staged: bool,
}

/// `path` without a trailing slash.
fn trimmed(path: &Path) -> PathBuf {
    let text = path.as_os_str().to_string_lossy();
    PathBuf::from(text.trim_end_matches('/'))
}

impl Repository {
    /// Whether the folder at `path`, relative to the working tree, has a
    /// `.git` of its own.
    fn has_own_git(&self, path: &Path) -> bool {
        self.work_dir()
            .is_some_and(|root| root.join(trimmed(path)).join(".git").exists())
    }

    /// Where the repository at `path` fetches from: `origin`, or else its
    /// first remote.
    fn nested_url(&self, path: &Path) -> Option<String> {
        let root = self.work_dir()?.join(path);
        let git = self.git().without_log();
        let url = |name: &str| {
            git.run(
                &git.command(["config", "--get", &format!("remote.{name}.url")])
                    .cwd(&root),
            )
            .ok()
            .map(|output| output.stdout_lossy().trim().to_owned())
            .filter(|url| !url.is_empty())
        };
        url("origin").or_else(|| {
            let remotes = git.run(&git.command(["remote"]).cwd(&root)).ok()?;
            let first = remotes.stdout_lossy().lines().next()?.to_owned();
            url(&first)
        })
    }

    /// The repositories inside this one among `changes`: untracked folders
    /// with their own `.git`, and staged gitlinks `submodules` doesn't
    /// list.
    #[must_use]
    pub fn nested_repositories(
        &self,
        changes: &[Change],
        submodules: &[Submodule],
    ) -> Vec<NestedRepository> {
        changes
            .iter()
            .filter_map(|change| {
                let path = trimmed(&change.path);
                let staged = match change.kind {
                    ChangeKind::Untracked => false,
                    ChangeKind::Tracked {
                        index: Some(EntryStatus::Added),
                        ..
                    } if change.submodule => true,
                    _ => return None,
                };
                if staged {
                    if submodules.iter().any(|s| s.path == path) {
                        return None;
                    }
                } else if !self.has_own_git(&path) {
                    return None;
                }
                Some(NestedRepository {
                    url: self.nested_url(&path),
                    path,
                    staged,
                })
            })
            .collect()
    }

    /// Untracked folders with their own `.git` within `paths` (everything
    /// when empty), relative to the working tree.
    fn untracked_nested(&self, paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
        let root = self.work_tree()?;
        let mut args: Vec<OsString> = ["ls-files", "--others", "--exclude-standard", "-z"]
            .iter()
            .map(OsString::from)
            .collect();
        if !paths.is_empty() {
            args.push("--".into());
            args.extend(paths.iter().map(|path| path.as_os_str().to_owned()));
        }
        let listed = self
            .git()
            .without_log()
            .run(&self.git().command(args).cwd(root))?;
        Ok(listed
            .stdout_lossy()
            .split('\0')
            .filter(|entry| entry.ends_with('/'))
            .map(|entry| trimmed(Path::new(entry)))
            .filter(|path| self.has_own_git(path))
            .collect())
    }

    /// Stages `paths`, leaving out any repository inside this one, which
    /// `git add` would record as a bare commit id.
    ///
    /// # Errors
    /// When only such repositories were asked for, or Git can't stage.
    pub(crate) fn stage_leaving_nested(&self, paths: &[PathBuf]) -> Result<()> {
        let nested = self.untracked_nested(paths)?;
        if nested.is_empty() {
            return self.run_with_paths(&["add", "--all"], paths);
        }
        let asked: Vec<PathBuf> = paths
            .iter()
            .filter(|path| !nested.contains(&trimmed(path)))
            .cloned()
            .collect();
        if asked.is_empty() {
            return Err(Error::Refused(nested_refusal(&nested)));
        }
        let mut specs = asked;
        specs.extend(nested.iter().map(|path| exclude(path)));
        self.run_with_paths(&["add", "--all"], &specs)
    }

    /// Stages every change, leaving out repositories inside this one.
    pub(crate) fn stage_all_leaving_nested(&self) -> Result<()> {
        let nested = self.untracked_nested(&[])?;
        let mut specs = vec![PathBuf::from(":/")];
        specs.extend(nested.iter().map(|path| exclude(path)));
        self.run_with_paths(&["add", "--all"], &specs)
    }

    /// Records the repository at `path` as a submodule fetched from `url`,
    /// in place: its folder and history stay as they are. Unstages it first
    /// if it was staged as a bare commit id.
    ///
    /// # Errors
    /// When Git refuses, such as for a URL it can't use.
    pub fn add_nested_as_submodule(&self, path: &Path, url: &str) -> Result<()> {
        let staged = self
            .git()
            .run(
                &self
                    .git()
                    .command([
                        OsString::from("--literal-pathspecs"),
                        "ls-files".into(),
                        "-s".into(),
                        "--".into(),
                        path.as_os_str().to_owned(),
                    ])
                    .cwd(self.work_tree()?),
            )?
            .stdout_lossy()
            .starts_with("160000 ");
        if staged {
            self.run_with_paths(
                &["--literal-pathspecs", "rm", "--cached", "-q", "-f"],
                &[path.to_path_buf()],
            )?;
        }
        self.add_submodule(url, path)
    }
}

fn exclude(path: &Path) -> PathBuf {
    PathBuf::from(format!(":(exclude,literal){}", path.display()))
}

fn nested_refusal(nested: &[PathBuf]) -> String {
    match nested {
        [one] => format!(
            "{} is a repository of its own. Staging it would record only its current commit, and anyone else would get an empty folder. Add it as a submodule, or add it to .gitignore.",
            one.display()
        ),
        _ => "These are repositories of their own. Staging them would record only their current commits, and anyone else would get empty folders. Add them as submodules, or add them to .gitignore.".to_owned(),
    }
}

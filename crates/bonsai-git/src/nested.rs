//! Repositories inside the working tree that aren't submodules: a folder
//! with its own `.git`. `git add` records one as a bare commit id (a
//! gitlink) with no `.gitmodules` entry, so anyone else who clones gets an
//! empty folder. Bonsai keeps them out of staging and offers to add them
//! as submodules instead.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::{Change, ChangeKind, EntryStatus, Error, Repository, Result, only_here::is_local_url};

/// A repository of its own inside this one's working tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct NestedRepository {
    /// Relative to the working tree, without a trailing slash.
    pub path: PathBuf,
    /// Where others can clone it from: its `origin`, or else its first
    /// remote, without any user name or password. `None` when it has no
    /// remote, or only one that's a folder or a relative path.
    pub url: Option<String>,
    /// Whether it's staged already, as a commit id with no `.gitmodules`
    /// entry.
    pub staged: bool,
    /// Whether its folder still has a repository in it, as a staged one
    /// may not.
    pub present: bool,
    /// Whether it has no commit yet, so it can't be a submodule.
    pub unborn: bool,
    /// Whether its current commit is on none of its remote branches, so
    /// others couldn't fetch it.
    pub unpushed: bool,
}

/// `path` without a trailing slash.
fn trimmed(path: &Path) -> PathBuf {
    let bytes = path.as_os_str().as_encoded_bytes();
    let mut end = bytes.len();
    while end > 1 && bytes[end - 1] == b'/' {
        end -= 1;
    }
    crate::path::path_from_bytes(&bytes[..end])
}

/// `url` without a password, and for HTTP without a user name either: an
/// SSH URL keeps its user, such as `git@`, which the server needs.
fn without_userinfo(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let host_end = rest.find('/').unwrap_or(rest.len());
    let Some(at) = rest[..host_end].rfind('@') else {
        return url.to_owned();
    };
    let (user, host) = (&rest[..at], &rest[at + 1..]);
    if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
        return format!("{scheme}://{host}");
    }
    let user = user.split_once(':').map_or(user, |(name, _)| name);
    format!("{scheme}://{user}@{host}")
}

/// A pathspec matching exactly `path`, with `magic` such as `exclude`.
fn literal(magic: &str, path: &Path) -> PathBuf {
    let mut spec = OsString::from(format!(":({magic}literal)"));
    spec.push(path.as_os_str());
    PathBuf::from(spec)
}

impl Repository {
    /// Whether the folder at `path`, relative to the working tree, has a
    /// `.git` of its own.
    fn has_own_git(&self, path: &Path) -> bool {
        self.work_dir()
            .is_some_and(|root| root.join(trimmed(path)).join(".git").exists())
    }

    /// Git in the repository at `path` and never in this one around it.
    fn nested_git(&self, path: &Path, args: &[&str]) -> Option<String> {
        let folder = self.work_dir()?.join(path);
        let ceiling = folder.parent()?.to_path_buf();
        let git = self.git().without_log();
        // Its own .git only, never a repository around it.
        let mut full = vec!["--git-dir=.git"];
        full.extend_from_slice(args);
        let output = git
            .run(
                &git.command(full)
                    .cwd(&folder)
                    .env("GIT_CEILING_DIRECTORIES", ceiling.as_os_str())
                    .env("GIT_NO_LAZY_FETCH", "1"),
            )
            .ok()?;
        Some(output.stdout_lossy().trim().to_owned())
    }

    fn describe_nested(&self, path: PathBuf, staged: bool) -> NestedRepository {
        let present = self.has_own_git(&path);
        if !present {
            return NestedRepository {
                path,
                staged,
                ..NestedRepository::default()
            };
        }
        let url_of = |name: &str| {
            self.nested_git(&path, &["config", "--get", &format!("remote.{name}.url")])
                .filter(|url| !url.is_empty())
        };
        let url = url_of("origin")
            .or_else(|| {
                let remotes = self.nested_git(&path, &["remote"])?;
                url_of(remotes.lines().next()?)
            })
            .filter(|url| !is_local_url(url))
            .map(|url| without_userinfo(&url));
        let head = self
            .nested_git(&path, &["rev-parse", "-q", "--verify", "HEAD"])
            .filter(|head| !head.is_empty());
        // No commit, as opposed to a repository Git can't read.
        let unborn = head.is_none()
            && self
                .nested_git(&path, &["symbolic-ref", "-q", "HEAD"])
                .is_some();
        if head.is_none() && !unborn {
            return NestedRepository {
                path,
                staged,
                ..NestedRepository::default()
            };
        }
        // A remote branch or a tag others can fetch it by.
        let unpushed = !unborn
            && self
                .nested_git(
                    &path,
                    &[
                        "for-each-ref",
                        "--count=1",
                        "--contains=HEAD",
                        "--format=x",
                        "refs/remotes",
                        "refs/tags",
                    ],
                )
                .is_some_and(|found| found.is_empty());
        NestedRepository {
            path,
            url,
            staged,
            present,
            unborn,
            unpushed,
        }
    }

    /// Paths `.gitmodules` gives submodules.
    fn gitmodules_paths(&self) -> HashSet<PathBuf> {
        let Some(root) = self.work_dir() else {
            return HashSet::new();
        };
        if !root.join(".gitmodules").exists() {
            return HashSet::new();
        }
        let git = self.git().without_log();
        // Names can have spaces, so records are split on NULs.
        git.run_unchecked(
            &git.command([
                "config",
                "-z",
                "-f",
                ".gitmodules",
                "--get-regexp",
                r"\.path$",
            ])
            .cwd(root),
        )
        .map_or_default(|output| {
            output
                .stdout_lossy()
                .split('\0')
                .filter_map(|record| record.split_once('\n').map(|(_, path)| PathBuf::from(path)))
                .collect()
        })
    }

    /// The repositories inside this one among `changes`: untracked folders
    /// with their own `.git`, and staged gitlinks `.gitmodules` doesn't
    /// list. Ones staged by mistake come first.
    #[must_use]
    pub fn nested_repositories(&self, changes: &[Change]) -> Vec<NestedRepository> {
        let mut modules: Option<HashSet<PathBuf>> = None;
        let mut found: Vec<NestedRepository> = changes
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
                    let modules = modules.get_or_insert_with(|| self.gitmodules_paths());
                    if modules.contains(&path) {
                        return None;
                    }
                } else if !self.has_own_git(&path) {
                    return None;
                }
                Some(self.describe_nested(path, staged))
            })
            .collect();
        found.sort_by_key(|nested| !nested.staged);
        found
    }

    /// Untracked folders with their own `.git` within `paths` (everything
    /// when empty), relative to the working tree.
    fn untracked_nested(&self, paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
        let root = self.work_tree()?;
        let git = self.git().without_log();
        let list = |chunk: &[PathBuf]| -> Result<Vec<PathBuf>> {
            let mut args: Vec<OsString> = [
                "--literal-pathspecs",
                "ls-files",
                "--others",
                "--exclude-standard",
                "-z",
            ]
            .iter()
            .map(OsString::from)
            .collect();
            if !chunk.is_empty() {
                args.push("--".into());
                args.extend(chunk.iter().map(|path| path.as_os_str().to_owned()));
            }
            let listed = git.run(&git.command(args).cwd(root))?;
            // Without --directory, only folders Git sees as repositories of
            // their own end in a slash.
            Ok(listed
                .stdout
                .split(|&b| b == 0)
                .filter(|entry| entry.ends_with(b"/"))
                .map(|entry| trimmed(&crate::path::path_from_bytes(entry)))
                .filter(|path| self.has_own_git(path))
                .collect())
        };
        if paths.is_empty() {
            return list(&[]);
        }
        // `ls-files` has no --pathspec-from-file; batches keep argv short.
        let mut nested = Vec::new();
        for chunk in paths.chunks(256) {
            nested.extend(list(chunk)?);
        }
        Ok(nested)
    }

    /// Stages `paths`, leaving out any repository inside this one, which
    /// `git add` would record as a bare commit id.
    ///
    /// # Errors
    /// When only such repositories were asked for, or Git can't stage.
    pub(crate) fn stage_leaving_nested(&self, paths: &[PathBuf]) -> Result<()> {
        let nested = self.untracked_nested(paths)?;
        let asked: Vec<PathBuf> = paths
            .iter()
            .filter(|path| !nested.contains(&trimmed(path)))
            .map(|path| literal("", path))
            .collect();
        if asked.is_empty() {
            return Err(Error::Refused(nested_refusal(&nested)));
        }
        let mut specs = asked;
        specs.extend(nested.iter().map(|path| literal("exclude,", path)));
        self.run_with_paths(&["add", "--all"], &specs)
    }

    /// Stages every change, leaving out repositories inside this one.
    pub(crate) fn stage_all_leaving_nested(&self) -> Result<()> {
        let nested = self.untracked_nested(&[])?;
        let mut specs = vec![PathBuf::from(":/")];
        specs.extend(nested.iter().map(|path| literal("exclude,", path)));
        self.run_with_paths(&["add", "--all"], &specs)
    }

    /// Records the repository at `path` as a submodule fetched from `url`,
    /// in place: its folder and history stay as they are. Unstages it first
    /// if it was staged as a bare commit id.
    ///
    /// # Errors
    /// When Git refuses, such as for a repository with no commit.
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
        self.add_submodule(&without_userinfo(url), path)
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_a_password_from_a_url() {
        assert_eq!(
            without_userinfo("https://ada:tok3n@example.com/lib.git"),
            "https://example.com/lib.git"
        );
        assert_eq!(
            without_userinfo("ssh://git@example.com/lib.git"),
            "ssh://git@example.com/lib.git"
        );
        assert_eq!(
            without_userinfo("ssh://git:pw@example.com:7999/lib.git"),
            "ssh://git@example.com:7999/lib.git"
        );
        assert_eq!(
            without_userinfo("git@example.com:team/lib.git"),
            "git@example.com:team/lib.git"
        );
        assert_eq!(
            without_userinfo("https://example.com/a@b/lib.git"),
            "https://example.com/a@b/lib.git"
        );
        assert_eq!(
            trimmed(Path::new("vendor/lib//")),
            PathBuf::from("vendor/lib")
        );
    }
}

//! Sparse checkout: only some folders of a large repository on disk, the
//! rest left out of the working tree (CONTEXT.md: Sparse checkout).
//!
//! Bonsai uses Git's cone mode, where each entry is a folder and the files at
//! the top of the repository are always there.

use crate::{Error, GitVersion, Repository, Result};

/// `--sparse-index` arrived in Git 2.32.
pub const SPARSE_INDEX_SINCE: GitVersion = GitVersion::new(2, 32, 0);

/// Whether the working tree is sparse, and which folders it has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SparseCheckout {
    pub enabled: bool,
    /// The folders checked out, relative to the root, without a trailing
    /// slash. Empty with `enabled` means only the top-level files.
    pub folders: Vec<String>,
    /// Whether the patterns are folders (cone mode). Bonsai only edits
    /// those; other patterns are shown as they are.
    pub cone: bool,
    /// Whether the index keeps left-out folders as one entry each
    /// (`index.sparse`), which makes status and commits faster.
    pub sparse_index: bool,
}

impl Repository {
    fn sparse_git<I, S>(&self, args: I) -> Result<crate::Output>
    where
        I: IntoIterator<Item = S>,
        S: Into<std::ffi::OsString>,
    {
        self.git().run(&self.git().command(args).cwd(self.root()))
    }

    /// The working tree's sparse checkout, read from `core.sparseCheckout`
    /// and `git sparse-checkout list`.
    pub fn sparse_checkout(&self) -> Result<SparseCheckout> {
        let enabled = self
            .git()
            .run_unchecked(
                &self
                    .git()
                    .command(["config", "--bool", "core.sparseCheckout"])
                    .cwd(self.root()),
            )
            .is_ok_and(|output| output.stdout_lossy().trim() == "true");
        if !enabled {
            return Ok(SparseCheckout {
                cone: true,
                ..SparseCheckout::default()
            });
        }
        let flag = |key: &str| {
            self.git()
                .run_unchecked(
                    &self
                        .git()
                        .command(["config", "--bool", key])
                        .cwd(self.root()),
                )
                .is_ok_and(|output| output.stdout_lossy().trim() == "true")
        };
        let cone = flag("core.sparseCheckoutCone");
        let list = self.sparse_git(["sparse-checkout", "list"])?;
        let text = list.stdout_lossy();
        Ok(SparseCheckout {
            enabled,
            folders: if cone {
                parse_sparse_list(&text)
            } else {
                text.lines()
                    .filter(|line| !line.trim().is_empty())
                    .map(str::to_owned)
                    .collect()
            },
            cone,
            sparse_index: flag("index.sparse"),
        })
    }

    /// Checks out only `folders` (and the top-level files), turning sparse
    /// checkout on if it is off. Files in other folders leave the working
    /// tree but stay in history.
    ///
    /// `sparse_index` turns the sparse index on or off (Git 2.32 and later);
    /// `None` leaves it as it is.
    pub fn set_sparse_folders(&self, folders: &[String], sparse_index: Option<bool>) -> Result<()> {
        let current = self.sparse_checkout()?;
        if current.enabled && !current.cone {
            return Err(Error::Refused(
                "This sparse checkout uses patterns, not folders. Check out everything first, then choose folders."
                    .to_owned(),
            ));
        }
        let mut args = vec![
            "sparse-checkout".to_owned(),
            "set".to_owned(),
            "--cone".to_owned(),
        ];
        if let Some(on) = sparse_index
            && self.git().version() >= SPARSE_INDEX_SINCE
        {
            args.push(
                if on {
                    "--sparse-index"
                } else {
                    "--no-sparse-index"
                }
                .to_owned(),
            );
        }
        args.push("--".to_owned());
        args.extend(without_nested(folders));
        self.sparse_git(args)?;
        Ok(())
    }

    /// Checks every file out again and turns sparse checkout off.
    pub fn disable_sparse_checkout(&self) -> Result<()> {
        self.sparse_git(["sparse-checkout", "disable"])?;
        Ok(())
    }

    /// The folders directly inside `folder` in the checked-out commit,
    /// with their full paths.
    pub fn subfolders(&self, folder: &str) -> Result<Vec<String>> {
        let folder = folder.trim_matches('/');
        let output = self.sparse_git([
            "ls-tree".to_owned(),
            "-d".to_owned(),
            "--name-only".to_owned(),
            "-z".to_owned(),
            format!("HEAD:{folder}"),
        ])?;
        Ok(output
            .stdout_lossy()
            .split('\0')
            .filter(|name| !name.is_empty())
            .map(|name| format!("{folder}/{name}"))
            .collect())
    }

    /// The folders at the top of the checked-out commit, which a sparse
    /// checkout chooses from.
    pub fn top_level_folders(&self) -> Result<Vec<String>> {
        let output = self.sparse_git(["ls-tree", "-d", "--name-only", "-z", "HEAD"])?;
        Ok(output
            .stdout_lossy()
            .split('\0')
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect())
    }
}

/// `folders` without trailing slashes, and without any inside another
/// one listed, which cone mode would check out anyway.
#[must_use]
pub fn without_nested(folders: &[String]) -> Vec<String> {
    let folders: Vec<&str> = folders
        .iter()
        .map(|folder| folder.trim_matches('/'))
        .filter(|folder| !folder.is_empty())
        .collect();
    let mut kept: Vec<String> = Vec::new();
    for folder in &folders {
        let inside_another = folders.iter().any(|other| {
            folder
                .strip_prefix(other)
                .is_some_and(|rest| rest.starts_with('/'))
        });
        if !inside_another && !kept.iter().any(|k| k == folder) {
            kept.push((*folder).to_owned());
        }
    }
    kept
}

/// The folders in `git sparse-checkout list`'s output.
#[must_use]
pub fn parse_sparse_list(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| line.trim().trim_matches('/'))
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{parse_sparse_list, without_nested};

    #[test]
    fn drops_folders_inside_chosen_ones() {
        let folders = ["libs/core", "libs/", "app", "libs-old", "app"].map(str::to_owned);
        assert_eq!(without_nested(&folders), ["libs", "app", "libs-old"]);
    }

    #[test]
    fn reads_the_folder_list() {
        assert_eq!(
            parse_sparse_list("app\nlibs/core/\n\n"),
            ["app", "libs/core"]
        );
        assert_eq!(parse_sparse_list(""), Vec::<String>::new());
    }
}

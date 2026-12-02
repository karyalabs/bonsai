//! Sparse checkout: only some folders of a large repository on disk, the
//! rest left out of the working tree (CONTEXT.md: Sparse checkout).
//!
//! Bonsai uses Git's cone mode, where each entry is a folder and the files at
//! the top of the repository are always there.

use crate::{Repository, Result};

/// Whether the working tree is sparse, and which folders it has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SparseCheckout {
    pub enabled: bool,
    /// The folders checked out, relative to the root, without a trailing
    /// slash. Empty with `enabled` means only the top-level files.
    pub folders: Vec<String>,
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
            return Ok(SparseCheckout::default());
        }
        let list = self.sparse_git(["sparse-checkout", "list"])?;
        Ok(SparseCheckout {
            enabled,
            folders: parse_sparse_list(&list.stdout_lossy()),
        })
    }

    /// Checks out only `folders` (and the top-level files), turning sparse
    /// checkout on if it is off. Files in other folders leave the working
    /// tree but stay in history.
    pub fn set_sparse_folders(&self, folders: &[String]) -> Result<()> {
        let mut args = vec![
            "sparse-checkout".to_owned(),
            "set".to_owned(),
            "--cone".to_owned(),
        ];
        args.push("--".to_owned());
        args.extend(folders.iter().map(|f| f.trim_matches('/').to_owned()));
        self.sparse_git(args)?;
        Ok(())
    }

    /// Checks every file out again and turns sparse checkout off.
    pub fn disable_sparse_checkout(&self) -> Result<()> {
        self.sparse_git(["sparse-checkout", "disable"])?;
        Ok(())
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
    use super::parse_sparse_list;

    #[test]
    fn reads_the_folder_list() {
        assert_eq!(
            parse_sparse_list("app\nlibs/core/\n\n"),
            ["app", "libs/core"]
        );
        assert_eq!(parse_sparse_list(""), Vec::<String>::new());
    }
}

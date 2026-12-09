//! Resolutions Git remembers (`rerere`): telling which conflicts Git filled
//! in from an earlier resolution, and forgetting ones that were wrong.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use crate::{Error, Repository, Result};

/// `args`, then `path`.
fn with_path(args: &[&str], path: &Path) -> Vec<OsString> {
    let mut all: Vec<OsString> = args.iter().map(OsString::from).collect();
    all.push(path.as_os_str().to_owned());
    all
}

impl Repository {
    /// Where Git keeps something under its directory, shared between
    /// worktrees where Git shares it (`git rev-parse --git-path`).
    fn git_path(&self, name: &str) -> Result<PathBuf> {
        let output = self.git().run(
            &self
                .git()
                .command(["rev-parse", "--path-format=absolute", "--git-path", name])
                .cwd(self.root()),
        )?;
        Ok(PathBuf::from(output.stdout_lossy().trim()))
    }

    /// Whether the conflicted file at `path` holds a resolution Git
    /// remembered: no markers left, and the same text as a resolution in
    /// its cache. Git leaves such a file conflicted, unless
    /// `rerere.autoUpdate` stages it, so it can be checked first.
    ///
    /// # Errors
    /// When Git's directory can't be found.
    pub fn is_remembered_resolution(&self, path: &Path) -> Result<bool> {
        let Ok(text) = std::fs::read(self.root().join(path)) else {
            return Ok(false);
        };
        let Ok(entries) = std::fs::read_dir(self.git_path("rr-cache")?) else {
            return Ok(false);
        };
        Ok(entries.flatten().any(|entry| {
            std::fs::read(entry.path().join("postimage")).is_ok_and(|post| post == text)
        }))
    }

    /// Forgets the remembered resolution for `path` and puts the conflict
    /// back in the file, markers and all, so it can be resolved again.
    /// Changes made to the file since are replaced.
    ///
    /// # Errors
    /// When Git has nothing remembered for it, or can't restore the
    /// conflict, such as once it is marked resolved outside a merge.
    pub fn forget_resolution(&self, path: &Path) -> Result<()> {
        let unmerged = |repository: &Self| -> Result<bool> {
            let output = repository.git().run(
                &repository
                    .git()
                    .command(with_path(&["ls-files", "--unmerged", "--"], path))
                    .cwd(repository.root()),
            )?;
            Ok(!output.stdout.is_empty())
        };
        if !unmerged(self)? {
            // Marked resolved, as rerere.autoUpdate does: only a merge can
            // bring the conflict back into the index.
            if !self.git_dir().join("MERGE_HEAD").exists() {
                return Err(Error::Refused(format!(
                    "{} is already marked resolved, so its conflict can't be brought back here.",
                    path.display()
                )));
            }
            self.git().run(
                &self
                    .git()
                    .command(with_path(&["update-index", "--unresolve", "--"], path))
                    .cwd(self.root()),
            )?;
        }
        self.git().run(
            &self
                .git()
                .command(with_path(&["rerere", "forget", "--"], path))
                .cwd(self.root()),
        )?;
        self.git().run(
            &self
                .git()
                .command(with_path(&["checkout", "--merge", "--"], path))
                .cwd(self.root()),
        )?;
        Ok(())
    }

    /// How many resolutions Git remembers here.
    ///
    /// # Errors
    /// When Git's directory can't be found.
    pub fn remembered_resolution_count(&self) -> Result<usize> {
        let Ok(entries) = std::fs::read_dir(self.git_path("rr-cache")?) else {
            return Ok(0);
        };
        Ok(entries
            .flatten()
            .filter(|entry| entry.path().join("postimage").is_file())
            .count())
    }

    /// Forgets every resolution Git remembers here. The records of a
    /// conflict in progress stay, so finishing it still works.
    ///
    /// # Errors
    /// When the cache can't be read or changed.
    pub fn forget_all_resolutions(&self) -> Result<()> {
        let cache = self.git_path("rr-cache")?;
        let Ok(entries) = std::fs::read_dir(&cache) else {
            return Ok(());
        };
        // `MERGE_RR` names the conflicts in progress, as `id\tpath\0`.
        let merge_rr = std::fs::read(self.git_path("MERGE_RR")?).unwrap_or_default();
        let in_progress: Vec<&[u8]> = merge_rr
            .split(|b| *b == 0)
            .filter_map(|entry| entry.split(|b| *b == b'\t').next())
            .collect();
        for entry in entries.flatten() {
            let id = entry.file_name();
            if in_progress.contains(&id.as_encoded_bytes()) || !entry.path().is_dir() {
                continue;
            }
            std::fs::remove_dir_all(entry.path()).map_err(|source| Error::Io {
                path: entry.path(),
                source,
            })?;
        }
        Ok(())
    }
}

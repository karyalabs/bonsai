//! An anonymized copy of a repository, for a bug report: the same shape of
//! history (branches, merges, how many files each commit changes) with
//! every name, message, path and file's contents replaced, from
//! `git fast-export --anonymize`.

use std::path::Path;

use crate::{CancelToken, Error, Git, Repository, Result};

impl Repository {
    /// Writes an anonymized copy of every branch, tag and remote-tracking
    /// branch into a new repository at `dest`, which must not exist yet or
    /// be an empty folder, and checks out one of its branches. Dates and
    /// file modes stay as they are.
    ///
    /// # Errors
    /// When `dest` isn't empty, or Git can't export or import the history.
    pub fn anonymized_copy(&self, dest: &Path, cancel: Option<&CancelToken>) -> Result<()> {
        if std::fs::read_dir(dest).is_ok_and(|mut entries| entries.next().is_some()) {
            return Err(Error::Refused(format!(
                "{} isn't empty. Pick a new folder for the copy.",
                dest.display()
            )));
        }
        let git = self.git();
        let mut export = git
            .command([
                "fast-export",
                "--anonymize",
                // Signatures can't survive new contents anyway.
                "--signed-tags=strip",
                "--exclude=refs/bonsai/*",
                "--exclude=refs/stash",
                "--all",
            ])
            .cwd(self.root());
        if let Some(cancel) = cancel {
            export = export.cancel(cancel.clone());
        }
        // Small: every file's contents become a line like "anonymous blob 7".
        let stream = git.run(&export)?.stdout;
        std::fs::create_dir_all(dest).map_err(|source| Error::Io {
            path: dest.to_path_buf(),
            source,
        })?;
        let made = Self::import_anonymized(git, dest, stream, cancel);
        if made.is_err() {
            // Nothing half made stays behind.
            let _ = std::fs::remove_dir_all(dest.join(".git"));
        }
        made
    }

    fn import_anonymized(
        git: &Git,
        dest: &Path,
        stream: Vec<u8>,
        cancel: Option<&CancelToken>,
    ) -> Result<()> {
        git.run(
            &git.command(["init", "--quiet", "--initial-branch=ref0"])
                .cwd(dest),
        )?;
        let mut import = git
            .command(["fast-import", "--quiet"])
            .cwd(dest)
            .stdin(stream);
        if let Some(cancel) = cancel {
            import = import.cancel(cancel.clone());
        }
        git.run(&import)?;
        // Check out a branch, so the copy opens like any repository.
        let branches = git.run(
            &git.command([
                "for-each-ref",
                "--count=1",
                "--format=%(refname:short)",
                "refs/heads",
            ])
            .cwd(dest),
        )?;
        let branch = branches.stdout_lossy().trim().to_owned();
        if !branch.is_empty() {
            git.run(
                &git.command(["checkout", "--quiet", "--force", &branch])
                    .cwd(dest),
            )?;
        }
        Ok(())
    }
}

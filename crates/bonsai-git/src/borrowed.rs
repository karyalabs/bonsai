//! Objects a repository borrows from another one on disk (Git's
//! "alternates", from `clone --shared` or `--reference`): it breaks if
//! that one is deleted or cleans up, so Bonsai can copy them in.

use std::path::{Path, PathBuf};

use crate::{Error, Repository, Result};

impl Repository {
    /// The object folders this repository borrows objects from, as
    /// absolute paths, from `objects/info/alternates`.
    ///
    /// # Errors
    /// When Git can't say where the objects folder is.
    pub fn borrowed_objects(&self) -> Result<Vec<PathBuf>> {
        let objects = self.objects_dir()?;
        let Ok(text) = std::fs::read_to_string(objects.join("info/alternates")) else {
            return Ok(Vec::new());
        };
        Ok(text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| {
                let path = Path::new(line);
                // Relative paths are relative to this objects folder.
                if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    objects.join(path)
                }
            })
            .collect())
    }

    /// Copies every object this repository borrows into its own store and
    /// stops borrowing (what `clone --dissociate` does): `repack -a -d`,
    /// then the alternates file goes, kept aside until Git confirms
    /// nothing is missing.
    ///
    /// # Errors
    /// When repacking fails, or something would be missing without the
    /// other repository (then it keeps borrowing).
    pub fn stop_borrowing_objects(&self) -> Result<()> {
        let objects = self.objects_dir()?;
        let alternates = objects.join("info/alternates");
        if !alternates.exists() {
            return Ok(());
        }
        let git = self.git();
        git.run(&git.command(["repack", "-a", "-d", "-q"]).cwd(self.root()))?;
        let aside = objects.join("info/alternates.bonsai-old");
        let io = |source| Error::Io {
            path: alternates.clone(),
            source,
        };
        std::fs::rename(&alternates, &aside).map_err(io)?;
        let check = git.run_unchecked(
            &git.command([
                "fsck",
                "--connectivity-only",
                "--no-dangling",
                "--no-progress",
            ])
            .cwd(self.root()),
        )?;
        if !check.status.success() {
            std::fs::rename(&aside, &alternates).map_err(io)?;
            return Err(Error::Refused(
                "Some objects are still only in the other repository, so this one keeps \
                 borrowing them."
                    .to_owned(),
            ));
        }
        let _ = std::fs::remove_file(&aside);
        Ok(())
    }

    fn objects_dir(&self) -> Result<PathBuf> {
        let git = self.git();
        let out = git.run(
            &git.command([
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects",
            ])
            .cwd(self.root()),
        )?;
        Ok(PathBuf::from(out.stdout_lossy().trim()))
    }
}

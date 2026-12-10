//! Objects a repository borrows from another one on disk (Git's
//! "alternates", from `clone --shared` or `--reference`): it breaks if
//! that one is deleted or cleans up, so Bonsai can copy them in.

use std::path::{Path, PathBuf};

use crate::{Error, Repository, Result};

/// Where the alternates file waits while Git checks nothing is missing.
const SET_ASIDE: &str = "info/alternates.bonsai-old";

/// Puts back an alternates file left set aside by a check that never
/// finished (a crash or force quit), so the repository is whole again.
fn restore_set_aside(objects: &Path) -> Result<()> {
    let aside = objects.join(SET_ASIDE);
    let alternates = objects.join("info/alternates");
    if !aside.exists() || alternates.exists() {
        return Ok(());
    }
    std::fs::rename(&aside, &alternates).map_err(|source| {
        Error::Refused(format!(
            "Couldn't put back {} as {}, which this repository needs: {source}. Rename it back \
             to repair the repository.",
            aside.display(),
            alternates.display()
        ))
    })
}

/// Git writes alternates paths with C quoting when they start with `"`.
fn unquote(line: &str) -> String {
    let Some(inner) = line
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    else {
        return line.to_owned();
    };
    let mut out = Vec::new();
    let mut bytes = inner.bytes();
    while let Some(byte) = bytes.next() {
        if byte != b'\\' {
            out.push(byte);
            continue;
        }
        match bytes.next() {
            Some(b'n') => out.push(b'\n'),
            Some(b't') => out.push(b'\t'),
            Some(digit @ b'0'..=b'3') => {
                let mut value = u32::from(digit - b'0');
                for _ in 0..2 {
                    if let Some(next @ b'0'..=b'7') = bytes.next() {
                        value = value * 8 + u32::from(next - b'0');
                    }
                }
                out.push(u8::try_from(value).unwrap_or(b'?'));
            }
            Some(other) => out.push(other),
            None => out.push(b'\\'),
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Repository {
    /// The object folders this repository borrows objects from, as
    /// absolute paths, from `objects/info/alternates`.
    ///
    /// # Errors
    /// When Git can't say where the objects folder is.
    pub fn borrowed_objects(&self) -> Result<Vec<PathBuf>> {
        let objects = self.objects_dir()?;
        restore_set_aside(&objects)?;
        let Ok(text) = std::fs::read_to_string(objects.join("info/alternates")) else {
            return Ok(Vec::new());
        };
        Ok(text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| {
                let line = unquote(line);
                let path = Path::new(&line);
                // Relative paths are relative to this objects folder.
                let path = if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    objects.join(path)
                };
                path.canonicalize().unwrap_or(path)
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
        restore_set_aside(&objects)?;
        let alternates = objects.join("info/alternates");
        if !alternates.exists() {
            return Ok(());
        }
        let git = self.git();
        git.run(&git.command(["repack", "-a", "-d", "-q"]).cwd(self.root()))?;
        let aside = objects.join(SET_ASIDE);
        std::fs::rename(&alternates, &aside).map_err(|source| Error::Io {
            path: alternates.clone(),
            source,
        })?;
        let check = git.run_unchecked(
            &git.command([
                "fsck",
                "--connectivity-only",
                "--no-dangling",
                "--no-progress",
            ])
            .cwd(self.root()),
        );
        // Whatever went wrong, borrowing again keeps the repository whole.
        let failure = match check {
            Ok(output) if output.status.success() => None,
            Ok(_) => Some(Error::Refused(
                "Some objects are still only in the other repository, so this one keeps \
                 borrowing them."
                    .to_owned(),
            )),
            Err(error) => Some(error),
        };
        if let Some(failure) = failure {
            restore_set_aside(&objects)?;
            return Err(failure);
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

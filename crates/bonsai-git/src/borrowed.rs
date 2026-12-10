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
/// A malformed one is taken as written, as Git does.
fn unquote(line: &str) -> String {
    let Some(inner) = line
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    else {
        return line.to_owned();
    };
    let mut out = Vec::new();
    let mut bytes = inner.bytes().peekable();
    while let Some(byte) = bytes.next() {
        if byte != b'\\' {
            out.push(byte);
            continue;
        }
        let Some(escaped) = bytes.next() else {
            return line.to_owned();
        };
        out.push(match escaped {
            b'a' => 0x07,
            b'b' => 0x08,
            b'f' => 0x0c,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => 0x0b,
            b'0'..=b'3' => {
                let mut value = escaped - b'0';
                for _ in 0..2 {
                    match bytes.next_if(|next| (b'0'..=b'7').contains(next)) {
                        Some(digit) => value = value * 8 + (digit - b'0'),
                        None => return line.to_owned(),
                    }
                }
                value
            }
            other => other,
        });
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
        // Only reads: while a copy checks nothing is missing, its file is
        // set aside and listed from there.
        let text = std::fs::read_to_string(objects.join("info/alternates"))
            .or_else(|_| std::fs::read_to_string(objects.join(SET_ASIDE)));
        let Ok(text) = text else {
            return Ok(Vec::new());
        };
        Ok(text
            .lines()
            .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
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
        // Left in place, it would be put back next time.
        std::fs::remove_file(&aside).map_err(|source| Error::Io {
            path: aside.clone(),
            source,
        })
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

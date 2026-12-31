//! Skipped files: tracked files whose local edits Git leaves alone
//! (`git update-index --skip-worktree`), such as a settings file each person
//! changes for their own machine (CONTEXT.md: Skipped file).

use std::path::{Path, PathBuf};

use crate::{Error, Repository, Result};

impl Repository {
    /// The tracked files whose changes Git skips, sorted. Files a sparse
    /// checkout leaves out carry the same flag, so only ones on disk count.
    pub fn skipped_files(&self) -> Result<Vec<PathBuf>> {
        if self.is_bare() || !index_has_extended_flags(self.git_dir()) {
            return Ok(Vec::new());
        }
        let git = self.git();
        let output = git.run(&git.command(["ls-files", "-v", "-z"]).cwd(self.root()))?;
        let root = self.root();
        let mut skipped: Vec<PathBuf> = parse_skipped(&output.stdout)
            .into_iter()
            .filter(|path| root.join(path).symlink_metadata().is_ok())
            .collect();
        skipped.sort();
        Ok(skipped)
    }

    /// Whether a file on disk that Git skips, or was told to assume
    /// unchanged, differs from its staged version. Says yes when Git can't
    /// tell.
    pub(crate) fn has_skipped_changes(&self) -> bool {
        self.changed_skipped().unwrap_or(true)
    }

    fn changed_skipped(&self) -> Result<bool> {
        if self.is_bare() {
            return Ok(false);
        }
        let git = self.git();
        let run = |args: &[&str], stdin: &[u8]| {
            git.run(&git.command(args).cwd(self.root()).stdin(stdin.to_vec()))
                .map(|output| output.stdout)
        };
        let listed = run(&["ls-files", "-v", "-s", "-z"], b"")?;
        let (mut names, mut staged) = (Vec::new(), Vec::new());
        for entry in listed.split(|&b| b == 0) {
            // `S 100644 <oid> 0<tab><path>`; a small letter is one assumed
            // unchanged.
            let Some(tab) = entry.iter().position(|&b| b == b'\t') else {
                continue;
            };
            if entry[0] != b'S' && !entry[0].is_ascii_lowercase() {
                continue;
            }
            let (about, name) = (
                String::from_utf8_lossy(&entry[..tab]).into_owned(),
                &entry[tab + 1..],
            );
            let oid = about.split(' ').nth(2).unwrap_or_default().to_owned();
            let path = self.root().join(path_of(name));
            let Ok(metadata) = path.symlink_metadata() else {
                // Left out by a sparse checkout, or deleted.
                continue;
            };
            if metadata.is_symlink() {
                let target = std::fs::read_link(&path).unwrap_or_default();
                if run(&["cat-file", "blob", &oid], b"")? != target.as_os_str().as_encoded_bytes() {
                    return Ok(true);
                }
            } else if metadata.is_dir() {
                // A submodule, which `git worktree remove` looks after.
            } else if name.contains(&b'\n') {
                return Ok(true);
            } else {
                names.push(name);
                staged.push(oid);
            }
        }
        // As Git would stage each, then byte for byte: a file committed with
        // CRLF isn't changed because Git would now write LF.
        for filters in [&[][..], &["--no-filters"]] {
            if names.is_empty() {
                return Ok(false);
            }
            let mut stdin = names.join(&b'\n');
            stdin.push(b'\n');
            let args = [&["hash-object", "--stdin-paths"], filters].concat();
            let hashes = String::from_utf8_lossy(&run(&args, &stdin)?).into_owned();
            let hashes: Vec<&str> = hashes.lines().collect();
            if hashes.len() != names.len() {
                return Ok(true);
            }
            let changed: Vec<usize> = (0..names.len())
                .filter(|&at| hashes[at] != staged[at])
                .collect();
            names = changed.iter().map(|&at| names[at]).collect();
            staged = changed.iter().map(|&at| staged[at].clone()).collect();
        }
        Ok(!names.is_empty())
    }

    /// Makes Git skip, or stop skipping, the changes to tracked `paths`.
    /// Skipped changes leave Changes and every commit but stay on disk.
    ///
    /// # Errors
    /// Refuses to skip in a sparse checkout, where Git keeps the flag for
    /// the files it leaves out.
    pub fn set_skipped(&self, paths: &[PathBuf], skip: bool) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        if skip && self.sparse_checkout()?.enabled {
            return Err(Error::Refused(
                "Git can’t skip changes in a sparse checkout, which uses the same flag for the folders it leaves out.".into(),
            ));
        }
        let flag = if skip {
            "--skip-worktree"
        } else {
            "--no-skip-worktree"
        };
        let mut args: Vec<std::ffi::OsString> =
            vec!["update-index".into(), flag.into(), "--".into()];
        args.extend(paths.iter().map(|path| path.as_os_str().to_owned()));
        let git = self.git();
        git.run(&git.command(args).cwd(self.root()))?;
        Ok(())
    }
}

/// Whether the index can hold skip-worktree flags at all. They need index
/// version 3 or later, so a version 2 index (the usual one) spares reading
/// every entry.
fn index_has_extended_flags(git_dir: &Path) -> bool {
    use std::io::Read as _;
    let mut header = [0u8; 8];
    std::fs::File::open(git_dir.join("index"))
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok_and(|()| {
            &header[..4] == b"DIRC"
                && u32::from_be_bytes([header[4], header[5], header[6], header[7]]) >= 3
        })
}

fn path_of(name: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        PathBuf::from(std::ffi::OsStr::from_bytes(name))
    }
    #[cfg(not(unix))]
    PathBuf::from(String::from_utf8_lossy(name).into_owned())
}

/// The paths `git ls-files -v -z` tags `S`, skip-worktree.
fn parse_skipped(bytes: &[u8]) -> Vec<PathBuf> {
    bytes
        .split(|&b| b == 0)
        .filter_map(|entry| entry.strip_prefix(b"S "))
        .map(|path| PathBuf::from(String::from_utf8_lossy(path).into_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_skip_worktree_entries() {
        let output = b"H README.md\0S config/local.toml\0h cached.txt\0S a b.txt\0";
        assert_eq!(
            parse_skipped(output),
            [PathBuf::from("config/local.toml"), PathBuf::from("a b.txt")]
        );
    }
}

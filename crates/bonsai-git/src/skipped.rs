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

    /// Whether a skipped file on disk differs from its staged version. Says
    /// yes when Git can't tell.
    pub(crate) fn has_skipped_changes(&self) -> bool {
        let Ok(skipped) = self.skipped_files() else {
            return true;
        };
        if skipped.is_empty() {
            return false;
        }
        let git = self.git();
        let run = |args: Vec<std::ffi::OsString>, stdin: Vec<u8>| {
            git.run(&git.command(args).cwd(self.root()).stdin(stdin))
                .map(|output| output.stdout_lossy())
        };
        skipped.iter().any(|path| {
            // A link's content is where it points, which isn't hashed here.
            if self.root().join(path).is_symlink() {
                return true;
            }
            let mut staged = std::ffi::OsString::from(":./");
            staged.push(path);
            let staged = run(
                vec!["rev-parse".into(), "--verify".into(), staged],
                Vec::new(),
            );
            let there = run(
                vec![
                    "hash-object".into(),
                    "--".into(),
                    path.as_os_str().to_owned(),
                ],
                Vec::new(),
            );
            match (staged, there) {
                (Ok(staged), Ok(there)) => staged != there,
                _ => true,
            }
        })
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

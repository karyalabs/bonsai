//! Splitting one folder's history out into a new repository.

use std::path::{Component, Path, PathBuf};

use super::stream::{self, PathRule};
use crate::{Error, Repository, Result};

/// What a split made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitReport {
    /// The new repository's folder.
    pub destination: PathBuf,
    /// The branch it has, named like the one it came from.
    pub branch: String,
    /// Commits that touched the folder and were copied.
    pub commits: usize,
}

/// The folder as fast-export writes paths: `/`-separated, with a trailing
/// `/`, or `None` when it isn't a plain relative path inside the repository.
fn folder_prefix(folder: &Path) -> Option<Vec<u8>> {
    let mut prefix = Vec::new();
    for component in folder.components() {
        let Component::Normal(part) = component else {
            return None;
        };
        prefix.extend_from_slice(part.as_encoded_bytes());
        prefix.push(b'/');
    }
    (!prefix.is_empty()).then_some(prefix)
}

impl Repository {
    /// Makes a new repository at `destination` whose history is the current
    /// branch's history of `folder` alone, with the folder's contents at its
    /// root. Commits that never touched the folder are left out. This
    /// repository is only read.
    ///
    /// # Errors
    /// When HEAD isn't on a branch, the clone is shallow or partial,
    /// `destination` already has files in it, or the folder has no history.
    pub fn split_folder(&self, folder: &Path, destination: &Path) -> Result<SplitReport> {
        let refused = |message: &str| Err(Error::Refused(message.to_owned()));
        let Some(prefix) = folder_prefix(folder) else {
            return refused("Choose a folder inside the repository.");
        };
        let head = self.git().run_unchecked(
            &self
                .git()
                .command(["symbolic-ref", "-q", "HEAD"])
                .cwd(self.root()),
        )?;
        let reference = head.stdout_lossy().trim().to_owned();
        let Some(branch) = reference.strip_prefix("refs/heads/").map(str::to_owned) else {
            return refused("Switch to a branch first: the new repository takes its history.");
        };
        if self.is_shallow()? {
            return refused(
                "This is a shallow clone, so its history is cut off. Fetch the full history first.",
            );
        }
        if self.is_partial()? {
            return refused(
                "This is a partial clone, so some files' contents aren't here to copy.",
            );
        }
        if destination
            .read_dir()
            .is_ok_and(|mut entries| entries.next().is_some())
        {
            return refused("The new repository's folder isn't empty.");
        }

        let export = self.git_out([
            "-c",
            "core.quotePath=true",
            "fast-export",
            "--no-data",
            "--signed-tags=strip",
            "--reencode=yes",
            "--use-done-feature",
            reference.as_str(),
        ])?;
        let filtered =
            stream::filter_paths(&export, PathRule::Subdirectory(&prefix)).map_err(|message| {
                Error::Refused(format!(
                    "Bonsai could not read Git's history export: {message}"
                ))
            })?;
        drop(export);
        let commits = filtered.commits - filtered.pruned;
        if commits == 0 || filtered.emptied_refs.contains(&reference) {
            return refused("No commit on this branch has anything in that folder.");
        }

        let existed = destination.exists();
        let made = self.fill_split(destination, &branch, filtered.output);
        if made.is_err() {
            if existed {
                let _ = std::fs::remove_dir_all(destination.join(".git"));
            } else {
                let _ = std::fs::remove_dir_all(destination);
            }
        }
        made?;
        Ok(SplitReport {
            destination: destination.to_path_buf(),
            branch,
            commits,
        })
    }

    /// Creates the repository at `destination` and imports `stream`, whose
    /// blobs are borrowed from this repository until they are copied over.
    fn fill_split(&self, destination: &Path, branch: &str, stream: Vec<u8>) -> Result<()> {
        let git = self.git();
        let new = Repository::init(git, destination, Some(branch))?;
        let common = self.git_out(["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        let objects = PathBuf::from(String::from_utf8_lossy(&common).trim()).join("objects");
        let alternates = new.git_dir().join("objects/info/alternates");
        let io = |source| Error::Io {
            path: alternates.clone(),
            source,
        };
        std::fs::write(&alternates, format!("{}\n", objects.display())).map_err(io)?;
        let run = |args: &[&str]| git.run(&git.command(args.iter().copied()).cwd(new.root()));
        git.run(
            &git.command(["fast-import", "--quiet"])
                .cwd(new.root())
                .stdin(stream),
        )?;
        // Copy every borrowed object in, then stop borrowing.
        run(&["repack", "-a", "-d", "-q"])?;
        std::fs::remove_file(&alternates).map_err(io)?;
        run(&[
            "fsck",
            "--connectivity-only",
            "--no-dangling",
            "--no-progress",
        ])?;
        // Check the files out as they are: an LFS pointer stays a pointer
        // rather than being downloaded.
        git.run(
            &git.command(["reset", "--hard", "-q"])
                .cwd(new.root())
                .env("GIT_LFS_SKIP_SMUDGE", "1"),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_folders_as_prefixes() {
        assert_eq!(folder_prefix(Path::new("lib")), Some(b"lib/".to_vec()));
        assert_eq!(folder_prefix(Path::new("a/b/")), Some(b"a/b/".to_vec()));
        assert_eq!(folder_prefix(Path::new("")), None);
        assert_eq!(folder_prefix(Path::new("../x")), None);
        assert_eq!(folder_prefix(Path::new("/abs")), None);
        assert_eq!(folder_prefix(Path::new("./lib")), None);
    }
}

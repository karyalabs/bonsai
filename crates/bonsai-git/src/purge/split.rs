//! Splitting one folder's history out into a new repository.

use std::path::{Component, Path, PathBuf};

use std::ffi::OsString;

use super::{
    pattern::bytes_to_os,
    stream::{self, PathRule},
};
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
        let spec = |rev: &str| {
            let mut spec = OsString::from(rev);
            spec.push(bytes_to_os(prefix[..prefix.len() - 1].to_vec()));
            spec
        };
        let tree = self.git().run_unchecked(
            &self
                .git()
                .command([
                    OsString::from("rev-parse"),
                    OsString::from("--verify"),
                    OsString::from("-q"),
                    spec("HEAD:"),
                ])
                .cwd(self.root()),
        )?;
        let kind = self.git().run_unchecked(
            &self
                .git()
                .command([
                    OsString::from("cat-file"),
                    OsString::from("-t"),
                    spec("HEAD:"),
                ])
                .cwd(self.root()),
        )?;
        if !tree.status.success() || kind.stdout_lossy().trim() != "tree" {
            return refused("That folder isn't in the branch's latest commit.");
        }
        let expected_tree = tree.stdout_lossy().trim().to_owned();
        let format = self.git_out(["rev-parse", "--show-object-format"])?;
        if String::from_utf8_lossy(&format).trim() != "sha1" {
            return refused("Splitting isn't supported for SHA-256 repositories yet.");
        }
        let mut list: Vec<OsString> = ["ls-tree", "-r", "-z", "--full-tree", "HEAD", "--"]
            .map(OsString::from)
            .to_vec();
        list.push(bytes_to_os(prefix.clone()));
        let listing = self.git_out(list)?;
        if listing
            .split(|&b| b == 0)
            .any(|entry| entry.starts_with(b"160000 "))
        {
            return refused(
                "That folder has submodules in it, which the new repository couldn't keep track of.",
            );
        }
        if self.uses_lfs_in(&listing)? {
            return refused(
                "That folder has Git LFS files, which the new repository would get only as pointers.",
            );
        }
        if let Some(work_dir) = self.work_dir() {
            let resolved = destination.canonicalize().ok().or_else(|| {
                let parent = destination.parent()?.canonicalize().ok()?;
                Some(parent.join(destination.file_name()?))
            });
            let inside = resolved.is_some_and(|path| {
                work_dir
                    .canonicalize()
                    .is_ok_and(|root| path.starts_with(root))
            });
            if inside {
                return refused("Put the new repository outside this one.");
            }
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
        let made = self
            .fill_split(destination, &branch, filtered.output)
            .and_then(|new| {
                // The new tip must hold exactly what the folder holds now.
                let tip = new.git_out(["rev-parse", "HEAD^{tree}"])?;
                if String::from_utf8_lossy(&tip).trim() == expected_tree {
                    Ok(())
                } else {
                    Err(Error::Refused(
                        "The new repository's files didn't match the folder, so Bonsai removed it."
                            .to_owned(),
                    ))
                }
            });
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
    fn fill_split(&self, destination: &Path, branch: &str, stream: Vec<u8>) -> Result<Repository> {
        let git = self.git();
        let new = Repository::init(git, destination, Some(branch))?;
        let common = self.git_out(["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        let common = common.strip_suffix(b"\n").unwrap_or(&common).to_vec();
        let objects = PathBuf::from(bytes_to_os(common)).join("objects");
        let line = objects.as_os_str().as_encoded_bytes();
        if line.contains(&b'\n') || line.starts_with(b"#") || line.starts_with(b"\"") {
            return Err(Error::Refused(
                "This repository's folder name can't be shared with the new one.".to_owned(),
            ));
        }
        let alternates = new.git_dir().join("objects/info/alternates");
        let io = |source| Error::Io {
            path: alternates.clone(),
            source,
        };
        std::fs::write(&alternates, [line, b"\n"].concat()).map_err(io)?;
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
        Ok(new)
    }
}

impl Repository {
    /// Whether any blob in an `ls-tree -r -z` listing is stored with Git LFS.
    fn uses_lfs_in(&self, listing: &[u8]) -> Result<bool> {
        let paths: Vec<u8> = listing
            .split(|&b| b == 0)
            .filter_map(|entry| entry.splitn(2, |&b| b == b'\t').nth(1))
            .flat_map(|path| path.iter().copied().chain([0]))
            .collect();
        if paths.is_empty() {
            return Ok(false);
        }
        let output = self.git().run(
            &self
                .git()
                .command(["check-attr", "-z", "--stdin", "filter"])
                .cwd(self.root())
                .stdin(paths),
        )?;
        // <path> NUL filter NUL <value> NUL, repeated.
        Ok(output
            .stdout
            .split(|&b| b == 0)
            .skip(2)
            .step_by(3)
            .any(|value| value == b"lfs"))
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

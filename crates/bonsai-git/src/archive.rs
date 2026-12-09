//! Exporting a commit's files as an archive (`git archive`), without the
//! repository's history.

use std::path::Path;

use crate::{Error, Repository, Result};

/// The archive format `git archive` writes for a file name: `.zip`,
/// `.tar.gz` or `.tgz`, or `.tar`. Anything else is a ZIP.
#[must_use]
// The name is lowercased first.
#[allow(clippy::case_sensitive_file_extension_comparisons)]
pub fn archive_format(path: &Path) -> &'static str {
    let name = path
        .file_name()
        .map_or_default(|name| name.to_string_lossy().to_ascii_lowercase());
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        "tar.gz"
    } else if name.ends_with(".tar") {
        "tar"
    } else {
        "zip"
    }
}

/// A file and folder name for an archive of `rev`: the repository's folder
/// name and the revision, such as `orchard-v0.3.0`. Slashes in branch
/// names become dashes.
#[must_use]
pub fn archive_name(repository: &str, rev: &str) -> String {
    let rev: String = rev
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("{repository}-{}", rev.trim_matches('-'))
}

impl Repository {
    /// Writes the files of `rev` to an archive at `path`, inside a folder
    /// named `prefix`. The format follows the file name, see
    /// [`archive_format`].
    pub fn archive(&self, rev: &str, path: &Path, prefix: &str) -> Result<()> {
        let git = self.git();
        let prefix = format!("--prefix={}/", prefix.trim_end_matches('/'));
        let format = format!("--format={}", archive_format(path));
        let output = format!("--output={}", path.display());
        git.run(
            &git.command([
                "archive",
                format.as_str(),
                prefix.as_str(),
                output.as_str(),
                rev,
                "--",
            ])
            .cwd(self.root()),
        )?;
        Ok(())
    }
}

impl Repository {
    /// Writes every local branch and tag, with all their history, to a
    /// single bundle file at `path`: a backup, or a way to move the
    /// repository without a server. Clone opens it like a URL. LFS file
    /// contents aren't included, only their pointers.
    ///
    /// # Errors
    /// When there are no commits yet, the repository is a shallow or
    /// partial clone (the bundle would miss history or file contents), or
    /// Git fails. A bundle that fails to verify is removed.
    pub fn save_bundle(&self, path: &Path) -> Result<()> {
        if self.head_is_unborn()? {
            return Err(Error::Refused(
                "Nothing to save yet: make a first commit.".to_owned(),
            ));
        }
        if self.is_shallow()? {
            return Err(Error::Refused(
                "This repository has only recent history. Fetch the full history first, then save the bundle.".to_owned(),
            ));
        }
        if self.is_partial()? {
            return Err(Error::Refused(
                "This repository downloads file contents as needed, so a bundle would miss some. Clone it in full first.".to_owned(),
            ));
        }
        let git = self.git();
        // HEAD lets a clone pick a branch to check out. Bundles keep HEAD as
        // a commit, so Git guesses among the branches at that commit.
        // Notes too, so the backup keeps them.
        let args: [&std::ffi::OsStr; 8] = [
            "bundle".as_ref(),
            "create".as_ref(),
            "--quiet".as_ref(),
            path.as_os_str(),
            "HEAD".as_ref(),
            "--branches".as_ref(),
            "--tags".as_ref(),
            "--glob=refs/notes/*".as_ref(),
        ];
        let created = git.run(&git.command(args).cwd(self.root()));
        let verified = created.and_then(|_| {
            git.run(
                &git.command([
                    std::ffi::OsStr::new("bundle"),
                    "verify".as_ref(),
                    "--quiet".as_ref(),
                    path.as_os_str(),
                ])
                .cwd(self.root()),
            )
        });
        if let Err(error) = verified {
            let _ = std::fs::remove_file(path);
            return Err(error);
        }
        Ok(())
    }
}

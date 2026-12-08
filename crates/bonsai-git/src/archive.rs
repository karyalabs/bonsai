//! Exporting a commit's files as an archive (`git archive`), without the
//! repository's history.

use std::path::Path;

use crate::{Repository, Result};

/// The archive format `git archive` writes for a file name: `.zip`,
/// `.tar.gz` or `.tgz`, or `.tar`. Anything else is a ZIP.
#[must_use]
// The name is lowercased first.
#[allow(clippy::case_sensitive_file_extension_comparisons)]
pub fn archive_format(path: &Path) -> &'static str {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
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
    /// Writes every branch and tag, with all their history, to a single
    /// bundle file at `path`: a backup, or a way to move the repository
    /// without a server. Clone opens it like a URL. Fails when the
    /// repository has no branches or tags yet.
    pub fn save_bundle(&self, path: &Path) -> Result<()> {
        let git = self.git();
        let mut args: Vec<&std::ffi::OsStr> = vec![
            "bundle".as_ref(),
            "create".as_ref(),
            "--quiet".as_ref(),
            path.as_os_str(),
        ];
        // HEAD tells a clone which branch to check out.
        if !self.head_is_unborn()? {
            args.push("HEAD".as_ref());
        }
        args.extend::<[&std::ffi::OsStr; 2]>(["--branches".as_ref(), "--tags".as_ref()]);
        git.run(&git.command(args).cwd(self.root()))?;
        git.run(
            &git.command([
                std::ffi::OsStr::new("bundle"),
                "verify".as_ref(),
                "--quiet".as_ref(),
                path.as_os_str(),
            ])
            .cwd(self.root()),
        )?;
        Ok(())
    }
}

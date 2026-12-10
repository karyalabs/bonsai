//! Moving files already in history into Git LFS (`git lfs migrate
//! import`): every commit on every branch, tag and remote branch is
//! rewritten so the files are LFS pointers, after the same safety backup
//! and checks as a purge. It never pushes.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::{PurgeBlocker, RefChange, ref_changes};
use crate::{CancelToken, Error, Repository, Result};

/// Groups smaller than this in all are left out of the suggestions.
const SUGGEST_FROM: u64 = 1024 * 1024;

/// Files smaller than this are never suggested, and LFS pointers are
/// smaller.
const SMALLEST: u64 = 1024;

/// How many patterns are suggested.
const SUGGESTED: usize = 30;

/// One kind of file in history, by extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LfsCandidate {
    /// Such as `*.psd`.
    pub pattern: String,
    /// Distinct versions in history.
    pub versions: usize,
    /// Their size in all, uncompressed.
    pub bytes: u64,
    pub largest: u64,
    /// Whether `.gitattributes` already stores it with LFS, for new
    /// commits.
    pub tracked: bool,
}

/// What moving files into LFS would touch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LfsHistoryScan {
    pub candidates: Vec<LfsCandidate>,
    pub blockers: Vec<PurgeBlocker>,
    /// Whether Git LFS is installed.
    pub lfs_installed: bool,
}

/// The phase a running move is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LfsMigrateStep {
    Backup,
    Rewrite,
    Verify,
}

/// The outcome of moving files into LFS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LfsMigrateReport {
    /// The safety backup bundle.
    pub backup: PathBuf,
    pub patterns: Vec<String>,
    /// File versions now stored with LFS.
    pub versions: usize,
    pub bytes: u64,
    pub refs: Vec<RefChange>,
}

/// Whether `pattern` is one Bonsai offers: `*.` and an extension with no
/// wildcard, comma, slash or space, which `--include` would read wrongly.
#[must_use]
pub fn is_extension_pattern(pattern: &str) -> bool {
    pattern.strip_prefix("*.").is_some_and(|ext| {
        !ext.is_empty()
            && !ext.chars().any(|c| {
                c.is_whitespace() || matches!(c, ',' | '/' | '\\' | '*' | '?' | '[' | ']' | '!')
            })
    })
}

/// The pattern for a path's extension, such as `*.psd`.
fn extension_pattern(path: &str) -> Option<String> {
    let name = path.rsplit('/').next()?;
    let (stem, ext) = name.rsplit_once('.')?;
    let pattern = format!("*.{ext}");
    (!stem.is_empty() && is_extension_pattern(&pattern)).then_some(pattern)
}

impl Repository {
    /// Every blob version in branches, tags and remote branches of at least
    /// [`SMALLEST`], with its size, grouped by extension pattern.
    fn history_blobs_by_pattern(
        &self,
        cancel: Option<&CancelToken>,
    ) -> Result<HashMap<String, Vec<(String, u64)>>> {
        let git = self.git().without_log();
        let command = |args: &[&str]| {
            let command = git
                .command(args)
                .cwd(self.root())
                .env("GIT_NO_LAZY_FETCH", "1");
            match cancel {
                Some(token) => command.cancel(token.clone()),
                None => command,
            }
        };
        let objects = git
            .run(&command(&[
                "rev-list",
                "--objects",
                "--branches",
                "--tags",
                "--remotes",
                "--missing=allow-any",
            ]))?
            .stdout;
        let sized = git.run(
            &command(&[
                "cat-file",
                "--batch-check=%(objectname) %(objecttype) %(objectsize) %(rest)",
            ])
            .stdin(objects),
        )?;
        let mut groups: HashMap<String, Vec<(String, u64)>> = HashMap::new();
        let mut seen: HashSet<String> = HashSet::new();
        for line in sized.stdout_lossy().lines() {
            let mut fields = line.splitn(4, ' ');
            let (Some(oid), Some("blob"), Some(size), Some(path)) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let Ok(size) = size.parse::<u64>() else {
                continue;
            };
            if size < SMALLEST {
                continue;
            }
            let Some(pattern) = extension_pattern(path) else {
                continue;
            };
            if seen.insert(format!("{pattern} {oid}")) {
                groups
                    .entry(pattern)
                    .or_default()
                    .push((oid.to_owned(), size));
            }
        }
        Ok(groups)
    }

    /// The kinds of file in history worth moving into LFS, largest first,
    /// and whatever stops a move now.
    ///
    /// # Errors
    /// When Git can't read history, or it's cancelled.
    pub fn lfs_history_scan(&self, cancel: Option<&CancelToken>) -> Result<LfsHistoryScan> {
        let blockers = self.purge_blockers()?;
        let lfs_installed = self.lfs_version().is_some();
        if blockers.contains(&PurgeBlocker::NoCommits) {
            return Ok(LfsHistoryScan {
                blockers,
                lfs_installed,
                ..LfsHistoryScan::default()
            });
        }
        let tracked: HashSet<String> = self.lfs_tracked().unwrap_or_default().into_iter().collect();
        let groups = self.history_blobs_by_pattern(cancel)?;
        let mut candidates: Vec<LfsCandidate> = groups
            .into_iter()
            .map(|(pattern, blobs)| LfsCandidate {
                versions: blobs.len(),
                bytes: blobs.iter().map(|(_, size)| size).sum(),
                largest: blobs.iter().map(|(_, size)| *size).max().unwrap_or(0),
                tracked: tracked.contains(&pattern),
                pattern,
            })
            .filter(|candidate| candidate.bytes >= SUGGEST_FROM)
            .collect();
        candidates.sort_by(|a, b| {
            b.bytes
                .cmp(&a.bytes)
                .then_with(|| a.pattern.cmp(&b.pattern))
        });
        candidates.truncate(SUGGESTED);
        Ok(LfsHistoryScan {
            candidates,
            blockers,
            lfs_installed,
        })
    }

    /// Rewrites every branch, tag and remote branch so files matching
    /// `patterns` (each `*.ext`) are stored with Git LFS, after writing a
    /// safety backup to `backup_dir`. `.gitattributes` in every commit
    /// gets the patterns. Stashes keep the old history. It never pushes.
    ///
    /// # Errors
    /// When something blocks a rewrite, Git LFS isn't installed, or the
    /// rewrite fails; [`Error::Purge`] names the backup once there is one.
    pub fn lfs_migrate_history(
        &self,
        patterns: &[String],
        backup_dir: &Path,
        progress: &dyn Fn(LfsMigrateStep),
    ) -> Result<LfsMigrateReport> {
        let refused = |message: String| Error::Purge {
            message,
            backup: None,
        };
        if patterns.is_empty() {
            return Err(refused("Choose the kinds of file to move.".to_owned()));
        }
        if let Some(bad) = patterns.iter().find(|p| !is_extension_pattern(p)) {
            return Err(refused(format!(
                "{bad} isn't a pattern Bonsai can move. Use one like *.psd."
            )));
        }
        self.require_lfs()
            .map_err(|error| refused(error.to_string()))?;
        if let Some(blocker) = self.purge_blockers()?.first() {
            return Err(refused(blocker.lfs_message()));
        }
        let groups = self.history_blobs_by_pattern(None)?;
        let moving: Vec<&(String, u64)> = patterns
            .iter()
            .filter_map(|pattern| groups.get(pattern))
            .flatten()
            .collect();
        if moving.is_empty() {
            return Err(refused(
                "No file in this repository's history matches.".to_owned(),
            ));
        }

        progress(LfsMigrateStep::Backup);
        let backup = self.write_backup(backup_dir, &[])?;
        let failed = |error: Error| Error::Purge {
            message: error.to_string(),
            backup: Some(backup.clone()),
        };

        progress(LfsMigrateStep::Rewrite);
        let refs_before: BTreeMap<String, crate::Oid> = self.refs().map_err(failed)?;
        // Hooks that upload LFS files on push.
        self.lfs_git(["lfs", "install", "--local"])
            .map_err(failed)?;
        let include = format!("--include={}", patterns.join(","));
        self.lfs_git(["lfs", "migrate", "import", "--everything", include.as_str()])
            .map_err(failed)?;
        // `migrate import` leaves pointer files in the working tree (git-lfs
        // 3.4); put the real contents back.
        self.lfs_git(["lfs", "checkout"]).map_err(failed)?;

        progress(LfsMigrateStep::Verify);
        let after = self.history_blobs_by_pattern(None).map_err(failed)?;
        let left: usize = patterns
            .iter()
            .filter_map(|p| after.get(p))
            .map(Vec::len)
            .sum();
        if left > 0 {
            return Err(failed(Error::Refused(format!(
                "{left} matching file versions are still in history after the move."
            ))));
        }
        let refs_after = self.refs().map_err(failed)?;
        Ok(LfsMigrateReport {
            backup,
            patterns: patterns.to_vec(),
            versions: moving.len(),
            bytes: moving.iter().map(|(_, size)| size).sum(),
            refs: ref_changes(&refs_before, &refs_after),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_extension_patterns() {
        assert_eq!(extension_pattern("art/logo.psd").as_deref(), Some("*.psd"));
        assert_eq!(extension_pattern("a.tar.gz").as_deref(), Some("*.gz"));
        assert_eq!(extension_pattern(".env"), None);
        assert_eq!(extension_pattern("Makefile"), None);
        assert_eq!(extension_pattern("odd name.p d"), None);
        assert!(is_extension_pattern("*.psd"));
        for bad in ["*.p,sd", "*.", "psd", "*.*", "*.a/b", "*.[ab]"] {
            assert!(!is_extension_pattern(bad), "{bad}");
        }
    }
}

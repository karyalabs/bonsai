//! Deleted files: files removed in some commit and not in the working tree
//! now, found in history so they can be brought back (CONTEXT.md: Deleted
//! file).

use std::collections::HashSet;
use std::path::PathBuf;

use crate::{Oid, Repository, Result};

/// A file a commit deleted, with that commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeletedFile {
    pub path: String,
    /// The commit that deleted it; its first parent still has the file.
    pub oid: Oid,
    pub summary: String,
    pub author: String,
    /// Seconds since the epoch.
    pub time: i64,
}

/// How many commits back to look; enough for years of most repositories
/// while keeping the search quick on huge ones.
const SEARCH_DEPTH: &str = "--max-count=20000";

impl Repository {
    /// Files deleted in history reachable from HEAD that aren't tracked or
    /// on disk now, newest deletion first, each once.
    pub fn deleted_files(&self) -> Result<Vec<DeletedFile>> {
        let log = self.git().run(
            &self
                .git()
                .command([
                    "log",
                    SEARCH_DEPTH,
                    "--diff-filter=D",
                    "--name-only",
                    "--no-renames",
                    "-z",
                    "--format=%x1e%H%x1f%an%x1f%at%x1f%s",
                    "HEAD",
                    "--",
                ])
                .cwd(self.root()),
        )?;
        let tracked = self.git().run(
            &self
                .git()
                .command(["ls-files", "-z", "--cached"])
                .cwd(self.root()),
        )?;
        let tracked = tracked.stdout_lossy();
        let tracked: HashSet<&str> = tracked.split('\0').filter(|p| !p.is_empty()).collect();
        let mut seen = HashSet::new();
        let root = self.root();
        Ok(parse_deleted(&log.stdout_lossy())
            .into_iter()
            .filter(|file| seen.insert(file.path.clone()))
            .filter(|file| !tracked.contains(file.path.as_str()))
            .filter(|file| std::fs::symlink_metadata(root.join(&file.path)).is_err())
            .collect())
    }

    /// Writes `file` back to the working tree as it was just before the
    /// commit that deleted it, as a new, unstaged file.
    pub fn restore_deleted(&self, file: &DeletedFile) -> Result<()> {
        let parent = format!("{}^", file.oid.as_str());
        self.restore_from(&parent, &[PathBuf::from(&file.path)])
    }
}

/// Reads `git log --name-only -z --format=%x1e%H%x1f%an%x1f%at%x1f%s`.
#[must_use]
pub fn parse_deleted(text: &str) -> Vec<DeletedFile> {
    let mut files = Vec::new();
    for record in text.split('\u{1e}').filter(|r| !r.is_empty()) {
        let Some((header, names)) = record.split_once('\0') else {
            continue;
        };
        let mut fields = header.splitn(4, '\u{1f}');
        let (Some(oid), Some(author), Some(time), Some(summary)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        for path in names
            .split('\0')
            .map(|p| p.trim_start_matches('\n'))
            .filter(|p| !p.is_empty())
        {
            files.push(DeletedFile {
                path: path.to_owned(),
                oid: Oid::new(oid),
                summary: summary.to_owned(),
                author: author.to_owned(),
                time: time.parse().unwrap_or(0),
            });
        }
    }
    files
}

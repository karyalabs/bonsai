//! How two revisions differ: the commits each has that the other lacks,
//! where they split, and the size of the change since then.

use crate::{CommitInfo, Error, LogFilter, LogScope, Oid, Repository, Result};

/// `head` against `base`, as a pull request from `head` into `base` sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comparison {
    /// The commit `head` names.
    pub head_oid: Oid,
    /// The newest commit both have; `None` for unrelated histories.
    pub merge_base: Option<Oid>,
    /// Commits on `head` that `base` lacks, newest first, up to the limit.
    pub ahead: Vec<CommitInfo>,
    /// Commits on `base` that `head` lacks, newest first, up to the limit.
    pub behind: Vec<CommitInfo>,
    /// How many commits each side has, even past the limit.
    pub ahead_count: usize,
    pub behind_count: usize,
    /// What `head` changed since the merge base.
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
    /// Commits in `ahead` that `base` already has under another hash, such
    /// as ones cherry-picked or rebased onto it. Empty when the sides are
    /// too far apart to check.
    pub already_in_base: Vec<Oid>,
}

impl Comparison {
    /// The commits in `ahead` that `base` doesn't have in any form, oldest
    /// first as they'd be picked; `None` when some weren't loaded or one
    /// is a merge, which a pick can't take as it is.
    #[must_use]
    pub fn missing_from_base(&self) -> Option<Vec<Oid>> {
        if self.ahead.len() < self.ahead_count
            || self.ahead.iter().any(|commit| commit.parents.len() > 1)
        {
            return None;
        }
        Some(
            self.ahead
                .iter()
                .rev()
                .map(|commit| commit.oid.clone())
                .filter(|oid| !self.already_in_base.contains(oid))
                .collect(),
        )
    }
}

/// Past this many commits on the two sides together, finding which are
/// already in the base (by patch) takes too long to do on every compare.
const CHERRY_MARK_LIMIT: usize = 500;

impl Repository {
    /// Compares `head` with `base`, listing up to `limit` commits a side.
    ///
    /// # Errors
    /// When either revision doesn't exist.
    pub fn compare(&self, base: &str, head: &str, limit: usize) -> Result<Comparison> {
        let head_oid = self.git().run(
            &self
                .git()
                .command(["rev-parse", "--verify", "-q", &format!("{head}^{{commit}}")])
                .cwd(self.root()),
        )?;
        let head_oid = Oid::new(head_oid.stdout_lossy().trim());
        let counts = self.git().run(
            &self
                .git()
                .command([
                    "rev-list",
                    "--left-right",
                    "--count",
                    &format!("{base}...{head}"),
                    "--",
                ])
                .cwd(self.root()),
        )?;
        let counts = counts.stdout_lossy();
        let mut counts = counts.split_whitespace().map(|n| n.parse().unwrap_or(0));
        let behind_count = counts.next().unwrap_or(0);
        let ahead_count = counts.next().unwrap_or(0);
        let merge_base = self.git().run_unchecked(
            &self
                .git()
                .command(["merge-base", base, head])
                .cwd(self.root()),
        )?;
        let merge_base = merge_base
            .status
            .success()
            .then(|| merge_base.stdout_lossy().trim().to_owned())
            .filter(|oid| !oid.is_empty())
            .map(Oid::new);
        let side = |from: &str, not: &str| {
            self.log_filtered(
                &LogScope::Refs(vec![from.to_owned(), format!("^{not}")]),
                &LogFilter::default(),
                0,
                limit,
            )
        };
        let ahead = side(head, base)?;
        let already_in_base = if ahead_count > 0 && ahead_count + behind_count <= CHERRY_MARK_LIMIT
        {
            let marked = self.git().run(
                &self
                    .git()
                    .command([
                        "rev-list",
                        "--cherry-mark",
                        "--right-only",
                        "--no-merges",
                        &format!("{base}...{head}"),
                        "--",
                    ])
                    .cwd(self.root()),
            )?;
            marked
                .stdout_lossy()
                .lines()
                .filter_map(|line| line.strip_prefix('='))
                .map(|oid| Oid::new(oid.trim()))
                .collect()
        } else {
            Vec::new()
        };
        let behind = side(base, head)?;
        let (mut files_changed, mut insertions, mut deletions) = (0, 0, 0);
        if let Some(merge_base) = &merge_base {
            let stat = self.git().run(
                &self
                    .git()
                    .command(["diff", "--numstat", "-z", merge_base.as_str(), head])
                    .cwd(self.root()),
            )?;
            let stat = stat.stdout_lossy();
            // Renames put their two paths in their own NUL-separated fields
            // after an empty one; only records with counts are files.
            for record in stat.split('\0') {
                let mut fields = record.split('\t');
                let (Some(added), Some(removed)) = (fields.next(), fields.next()) else {
                    continue;
                };
                files_changed += 1;
                insertions += added.parse::<usize>().unwrap_or(0);
                deletions += removed.parse::<usize>().unwrap_or(0);
            }
        }
        Ok(Comparison {
            head_oid,
            merge_base,
            ahead,
            behind,
            ahead_count,
            behind_count,
            files_changed,
            insertions,
            deletions,
            already_in_base,
        })
    }

    /// The paths `head` changed since it left `base`, as a pull request
    /// from `head` into `base` lists them. Renames aren't looked for, which
    /// is slow on a large diff: a moved file is listed at both its paths.
    ///
    /// # Errors
    /// When either revision doesn't exist or they share no history.
    pub fn changed_paths(&self, base: &str, head: &str) -> Result<Vec<String>> {
        // One revision each: nothing that reads as an option or a range.
        let plain = |rev: &str| !rev.is_empty() && !rev.starts_with('-') && !rev.contains("..");
        if !plain(base) || !plain(head) {
            return Err(Error::Refused(format!(
                "{base} and {head} aren't two revisions to compare."
            )));
        }
        let output = self.git().run(
            &self
                .git()
                .command([
                    "diff",
                    "--name-only",
                    "--no-renames",
                    "-z",
                    "--end-of-options",
                    &format!("{base}...{head}"),
                    "--",
                ])
                .cwd(self.root()),
        )?;
        Ok(output
            .stdout_lossy()
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect())
    }
}

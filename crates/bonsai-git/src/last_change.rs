//! The commit that last changed each file and folder, as a file list on a
//! hosting site shows it.
//!
//! One `git log --name-only` walk, newest first, stopping once every file
//! has been seen: a file's last change is the first commit that names it,
//! and a folder's is the first that names anything in it. Merges list no
//! only files that differ from every parent (`--cc`), so a change made on
//! a merged branch counts, not the merge, while a file the merge itself
//! added or resolved counts as the merge's. Like `git log` without a path,
//! this goes by date, not by which side's change a merge kept.
//! (`git last-modified` does this faster from 2.52, but it is marked
//! experimental, and Bonsai supports Git from 2.31.)

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{CancelToken, Oid, Repository, Result};

/// A commit as a file list shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastChange {
    pub commit: Oid,
    /// After `.mailmap`.
    pub author: String,
    /// Seconds since the Unix epoch, when it was committed: what a newest
    /// first walk goes by.
    pub time: i64,
    pub summary: String,
}

/// How often found changes are handed over while the walk goes on.
const BATCH_EVERY: Duration = Duration::from_millis(250);

impl Repository {
    /// Finds the last change of each file in `rev` (or `HEAD`), and of
    /// each folder, keyed as the Files tree keys them:
    /// a file by its path, a folder by its path and a `/`. Calls `found`
    /// with what's new every so often and at the end, until every path is
    /// found, history ends or `cancel` is cancelled.
    /// With `since`, an earlier commit `rev` descends from, only commits
    /// after it are walked: what they change, to lay over its results.
    ///
    /// # Errors
    /// When `git log` fails. An unborn branch finds nothing. Files that
    /// are only in the index or work tree have no last change.
    pub fn last_changes(
        &self,
        rev: Option<&str>,
        since: Option<&str>,
        cancel: &CancelToken,
        mut found: impl FnMut(Vec<(String, Arc<LastChange>)>),
    ) -> Result<()> {
        let rev = rev.unwrap_or("HEAD");
        // Only what the commit has: a file it lacks would walk all history.
        let Ok(paths) = self.files_at(Some(rev)) else {
            return Ok(());
        };
        let mut wanted: HashSet<String> = paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        if wanted.is_empty() {
            return Ok(());
        }
        let mut folders: HashSet<String> = HashSet::new();
        let git = self.git();
        let mut args = vec![
            "log".to_owned(),
            "--no-show-signature".to_owned(),
            // The root commit's files too, whatever log.showRoot says.
            "--root".to_owned(),
            "--cc".to_owned(),
            "--no-renames".to_owned(),
            "--name-only".to_owned(),
            "-z".to_owned(),
            "--format=%x01%H%x1f%ct%x1f%aN%x1f%s".to_owned(),
            "--end-of-options".to_owned(),
            rev.to_owned(),
        ];
        if let Some(since) = since {
            args.push(format!("^{since}"));
        }
        args.push("--".to_owned());
        let mut stream = git.stream(&git.command(args).cwd(self.root()))?;
        let mut batch = Vec::new();
        let mut flushed = Instant::now();
        let mut current: Option<Arc<LastChange>> = None;
        while let Some(record) = stream.next_record(0)? {
            if cancel.is_cancelled() {
                return Ok(());
            }
            let text = String::from_utf8_lossy(&record);
            // A file name follows a newline after the header.
            let text = text.strip_prefix('\n').unwrap_or(&text);
            if let Some(header) = text.strip_prefix('\u{1}') {
                current = parse_header(header).map(Arc::new);
                if flushed.elapsed() >= BATCH_EVERY && !batch.is_empty() {
                    found(std::mem::take(&mut batch));
                    flushed = Instant::now();
                }
                continue;
            }
            let Some(change) = &current else { continue };
            if !wanted.remove(text) {
                continue;
            }
            // Each folder above it, until one already found: those above
            // that one were found with it.
            let mut end = text.len();
            while let Some(slash) = text[..end].rfind('/') {
                let folder = &text[..=slash];
                if !folders.insert(folder.to_owned()) {
                    break;
                }
                batch.push((folder.to_owned(), change.clone()));
                end = slash;
            }
            batch.push((text.to_owned(), change.clone()));
            if wanted.is_empty() {
                break;
            }
        }
        if !batch.is_empty() {
            found(batch);
        }
        Ok(())
    }
}

impl Repository {
    /// The commit `rev` names, or `None` when it names none (such as `HEAD`
    /// on an unborn branch).
    #[must_use]
    pub fn commit_of(&self, rev: &str) -> Option<String> {
        let git = self.git();
        let output = git
            .run_unchecked(
                &git.command(["rev-parse", "-q", "--verify", &format!("{rev}^{{commit}}")])
                    .cwd(self.root()),
            )
            .ok()?;
        let oid = output.stdout_lossy().trim().to_owned();
        (output.status.success() && !oid.is_empty()).then_some(oid)
    }

    /// Whether `ancestor` is `descendant` or one of its ancestors.
    #[must_use]
    pub fn descends_from(&self, descendant: &str, ancestor: &str) -> bool {
        let git = self.git();
        git.run_unchecked(
            &git.command(["merge-base", "--is-ancestor", ancestor, descendant])
                .cwd(self.root()),
        )
        .is_ok_and(|output| output.status.success())
    }
}

fn parse_header(header: &str) -> Option<LastChange> {
    let mut fields = header.splitn(4, '\u{1f}');
    let commit = Oid::new(fields.next()?.trim());
    let time = fields.next()?.parse().ok()?;
    let author = fields.next()?.to_owned();
    let summary = fields.next()?.trim_end().to_owned();
    Some(LastChange {
        commit,
        author,
        time,
        summary,
    })
}

/// Last changes by key, for tests and callers that want them all at once.
///
/// # Errors
/// As [`Repository::last_changes`].
pub fn all_last_changes(
    repository: &Repository,
    rev: Option<&str>,
) -> Result<HashMap<String, Arc<LastChange>>> {
    let mut all = HashMap::new();
    repository.last_changes(rev, None, &CancelToken::new(), |batch| {
        all.extend(batch);
    })?;
    Ok(all)
}

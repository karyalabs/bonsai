//! Finding file contents that were staged, or saved by a discard, but
//! never reached a commit, branch, stash or reflog: what a `reset --hard`
//! or `checkout -- .` leaves behind until garbage collection.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::{CancelToken, Error, Oid, Repository, Result};

/// How many lost files [`Repository::lost_files`] lists at most, newest
/// first.
const LISTED: usize = 500;

/// Files up to this size get a preview.
const PREVIEW_UP_TO: u64 = 256 * 1024;

/// How many lines a preview keeps.
const PREVIEW_LINES: usize = 8;

/// How many unreachable trees are read for names.
const TREES_READ: usize = 200;

/// A file's contents that nothing in the repository points to any more.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LostFile {
    pub oid: Oid,
    pub size: u64,
    /// Seconds since the Unix epoch when Git stored it, for one not yet
    /// packed.
    pub time: Option<i64>,
    /// Its path, when a lost tree, such as one a stash or `write-tree`
    /// left, names it.
    pub name: Option<String>,
    /// Its first lines, for text up to a size.
    pub preview: Option<String>,
    /// Whether it looks like binary data rather than text.
    pub binary: bool,
}

impl Repository {
    /// File contents that were staged or saved but are in no commit,
    /// branch, stash, reflog or the index, newest first: the ones a
    /// `reset --hard` or a discard left behind. Contents of lost commits
    /// are left out; Recover Lost Commits finds those. Reads the whole
    /// object store, so it can take a while.
    ///
    /// # Errors
    /// When Git can't check the object store, or it's cancelled.
    pub fn lost_files(&self, cancel: Option<&CancelToken>) -> Result<Vec<LostFile>> {
        let git = self.git().without_log();
        let command = |args: &[&str]| {
            let command = git.command(args).cwd(self.root());
            match cancel {
                Some(token) => command.cancel(token.clone()),
                None => command,
            }
        };
        // Lazy fetches in a partial clone would download what's missing.
        let fsck = git.run_unchecked(
            &command(&[
                "fsck",
                "--unreachable",
                "--no-progress",
                "--connectivity-only",
            ])
            .env("GIT_NO_LAZY_FETCH", "1"),
        )?;
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(Error::Cancelled);
        }
        if !fsck.status.success() && fsck.stdout.is_empty() {
            return Err(Error::Refused(format!(
                "Git couldn't check the repository: {}",
                String::from_utf8_lossy(&fsck.stderr).trim()
            )));
        }
        let text = fsck.stdout_lossy();
        // With no branch or tag yet, fsck only names the dangling tips, so
        // the files in lost trees are read from the trees themselves.
        let no_refs = String::from_utf8_lossy(&fsck.stderr).contains("No default references");
        let mut blobs: Vec<&str> = Vec::new();
        let mut trees: Vec<&str> = Vec::new();
        let mut commits: Vec<&str> = Vec::new();
        for line in text.lines() {
            let Some(rest) = line
                .strip_prefix("unreachable ")
                .or_else(|| line.strip_prefix("dangling "))
            else {
                continue;
            };
            match rest.split_once(' ') {
                Some(("blob", oid)) => blobs.push(oid.trim()),
                Some(("tree", oid)) => trees.push(oid.trim()),
                Some(("commit", oid)) => commits.push(oid.trim()),
                _ => {}
            }
        }
        if blobs.is_empty() && (!no_refs || trees.is_empty()) {
            return Ok(Vec::new());
        }
        // What lost commits hold is theirs: recovering the commit brings
        // it back with its history.
        let in_commits: HashSet<String> = if commits.is_empty() {
            HashSet::new()
        } else {
            git.run(
                &command(&["rev-list", "--objects", "--no-walk", "--stdin"])
                    .env("GIT_NO_LAZY_FETCH", "1")
                    .stdin(commits.join("\n") + "\n"),
            )?
            .stdout_lossy()
            .lines()
            .filter_map(|line| line.split(' ').next())
            .map(str::to_owned)
            .collect()
        };
        let mut blobs: Vec<String> = blobs
            .into_iter()
            .filter(|oid| !in_commits.contains(*oid))
            .map(str::to_owned)
            .collect();
        // Lost trees that aren't a lost commit's, such as `write-tree`'s,
        // name the files in them.
        let mut names: HashMap<String, String> = HashMap::new();
        for tree in trees
            .iter()
            .filter(|tree| !in_commits.contains(**tree))
            .take(TREES_READ)
        {
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return Err(Error::Cancelled);
            }
            let Ok(listed) = git.run(&command(&["ls-tree", "-r", "-z", tree])) else {
                continue;
            };
            for record in listed.stdout_lossy().split('\0') {
                let Some((meta, path)) = record.split_once('\t') else {
                    continue;
                };
                let mut fields = meta.split(' ');
                if let (Some(_), Some("blob"), Some(oid)) =
                    (fields.next(), fields.next(), fields.next())
                {
                    names
                        .entry(oid.to_owned())
                        .or_insert_with(|| path.to_owned());
                }
            }
        }
        if no_refs {
            // Nothing else reaches them, except the index.
            let staged: HashSet<String> = git
                .run(&command(&["ls-files", "-s", "-z"]))?
                .stdout_lossy()
                .split('\0')
                .filter_map(|record| record.split(' ').nth(1).map(str::to_owned))
                .collect();
            let known: HashSet<String> = blobs.iter().cloned().collect();
            let mut more: Vec<String> = names
                .keys()
                .filter(|oid| !known.contains(*oid) && !staged.contains(*oid))
                .cloned()
                .collect();
            more.sort_unstable();
            blobs.extend(more);
        }
        if blobs.is_empty() {
            return Ok(Vec::new());
        }
        let sizes = git.run(
            &command(&["cat-file", "--batch-check=%(objectname) %(objectsize)"])
                .stdin(blobs.join("\n") + "\n"),
        )?;
        let objects = self.common_dir().join("objects");
        let mut files: Vec<LostFile> = sizes
            .stdout_lossy()
            .lines()
            .filter_map(|line| {
                let (oid, size) = line.split_once(' ')?;
                let size = size.trim().parse().ok()?;
                let time = oid.get(..2).zip(oid.get(2..)).and_then(|(dir, rest)| {
                    let modified = std::fs::metadata(objects.join(dir).join(rest))
                        .ok()?
                        .modified()
                        .ok()?;
                    let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
                    i64::try_from(since.as_secs()).ok()
                });
                Some(LostFile {
                    oid: Oid::new(oid),
                    size,
                    time,
                    name: names.get(oid).cloned(),
                    preview: None,
                    binary: false,
                })
            })
            .collect();
        files.sort_by_key(|file| std::cmp::Reverse((file.time, file.size)));
        files.truncate(LISTED);
        for file in files.iter_mut().filter(|file| file.size <= PREVIEW_UP_TO) {
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return Err(Error::Cancelled);
            }
            let Ok(content) = git.run(&command(&["cat-file", "blob", file.oid.as_str()])) else {
                continue;
            };
            let head = &content.stdout[..content.stdout.len().min(8000)];
            file.binary = head.contains(&0);
            if !file.binary {
                let text = String::from_utf8_lossy(&content.stdout);
                file.preview = Some(
                    text.lines()
                        .take(PREVIEW_LINES)
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
            }
        }
        Ok(files)
    }

    /// Writes a lost file's contents to `destination`, a new file.
    ///
    /// # Errors
    /// When `destination` exists already, the contents are gone, or the
    /// file can't be written.
    pub fn save_lost_file(&self, oid: &Oid, destination: &Path) -> Result<()> {
        if !oid.as_str().chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::Refused(format!("{oid} isn't a file Git stored.")));
        }
        let content = self.git().run(
            &self
                .git()
                .command(["cat-file", "blob", oid.as_str()])
                .cwd(self.root())
                .env("GIT_NO_LAZY_FETCH", "1"),
        )?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)
            .map_err(|source| Error::Io {
                path: destination.to_owned(),
                source,
            })?;
        std::io::Write::write_all(&mut file, &content.stdout).map_err(|source| Error::Io {
            path: destination.to_owned(),
            source,
        })
    }
}

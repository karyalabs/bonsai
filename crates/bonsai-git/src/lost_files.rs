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
const PREVIEW_UP_TO: u64 = 64 * 1024;

/// How many lines a preview keeps, and how many characters of each.
const PREVIEW_LINES: usize = 8;
const PREVIEW_WIDTH: usize = 200;

/// How many lost trees are read for names.
const TREES_READ: usize = 200;

/// A file's contents that nothing in the repository points to any more.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LostFile {
    pub oid: Oid,
    pub size: u64,
    /// Seconds since the Unix epoch when Git last stored it, for one not
    /// yet packed.
    pub time: Option<i64>,
    /// Its path, when a lost tree or commit names it.
    pub name: Option<String>,
    /// Whether it's part of a commit nothing points to, rather than only
    /// staged or saved.
    pub from_commit: bool,
    /// Its first lines, for text up to a size.
    pub preview: Option<String>,
    /// Whether it looks like binary data rather than text.
    pub binary: bool,
}

/// What [`Repository::lost_files`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LostFiles {
    /// The newest, up to a limit.
    pub files: Vec<LostFile>,
    /// How many there are in all.
    pub total: usize,
}

/// Keeps the longer of two names for one blob: a subtree of a lost tree
/// names a file by its path in the subtree only.
fn name_blob(names: &mut HashMap<String, String>, oid: &str, path: &str) {
    let entry = names.entry(oid.to_owned()).or_default();
    if path.len() > entry.len() {
        path.clone_into(entry);
    }
}

/// Whether `text` has a merge's conflict markers, as the result Git
/// writes for a conflicted merge, rebase or cherry-pick does.
fn has_conflict_markers(text: &str) -> bool {
    let mut lines = text.lines();
    lines.any(|line| line.starts_with("<<<<<<< ")) && lines.any(|line| line.starts_with(">>>>>>> "))
}

fn preview_of(content: &[u8]) -> (Option<String>, bool) {
    let head = &content[..content.len().min(8000)];
    if head.contains(&0) {
        return (None, true);
    }
    let text = String::from_utf8_lossy(content);
    let lines: Vec<String> = text
        .lines()
        .take(PREVIEW_LINES)
        .map(|line| line.chars().take(PREVIEW_WIDTH).collect())
        .collect();
    (Some(lines.join("\n")), false)
}

impl Repository {
    /// File contents that are in no branch, tag, stash, reflog or the
    /// index, newest first: what a `reset --hard`, a discard or a checkout
    /// left behind, and the files of commits nothing points to. Reads the
    /// whole object store, so it can take a while.
    ///
    /// # Errors
    /// When Git can't check the object store, or it's cancelled.
    pub fn lost_files(&self, cancel: Option<&CancelToken>) -> Result<LostFiles> {
        let git = self.git().without_log();
        // Lazy fetches in a partial clone would download what's missing,
        // and fsck's words are translated.
        let command = |args: &[&str]| {
            let command = git
                .command(args)
                .cwd(self.root())
                .env("GIT_NO_LAZY_FETCH", "1")
                .env("LC_ALL", "C")
                .env("LANGUAGE", "C");
            match cancel {
                Some(token) => command.cancel(token.clone()),
                None => command,
            }
        };
        let cancelled = || cancel.is_some_and(CancelToken::is_cancelled);
        let fsck = git.run_unchecked(&command(&[
            "fsck",
            "--unreachable",
            "--no-progress",
            "--connectivity-only",
        ]))?;
        if cancelled() {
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
            return Ok(LostFiles::default());
        }
        // The files of lost commits, named by their paths there. A missing
        // object in a partial clone just leaves names out.
        let mut in_commits: HashMap<String, String> = HashMap::new();
        if !commits.is_empty()
            && let Ok(listed) = git.run(
                &command(&[
                    "rev-list",
                    "--objects",
                    "--no-walk",
                    "--missing=allow-any",
                    "--stdin",
                ])
                .stdin(commits.join("\n") + "\n"),
            )
        {
            for line in listed.stdout_lossy().lines() {
                if let Some((oid, path)) = line.split_once(' ') {
                    in_commits.insert(oid.to_owned(), path.to_owned());
                } else {
                    in_commits.insert(line.trim().to_owned(), String::new());
                }
            }
        }
        // A conflicted merge's own result, conflict markers and all, isn't
        // lost work.
        let mut leftovers: HashSet<String> = HashSet::new();
        if let Ok(listed) = git.run(&command(&["ls-tree", "-r", "-z", "AUTO_MERGE"])) {
            for record in listed.stdout_lossy().split('\0') {
                if let Some(oid) = record.split(['\t', ' ']).nth(2) {
                    leftovers.insert(oid.to_owned());
                }
            }
        }
        // Lost trees that aren't a lost commit's, such as a stash's or
        // `write-tree`'s, name the files in them.
        let mut names: HashMap<String, String> = HashMap::new();
        let mut subtrees: HashSet<String> = HashSet::new();
        let mut read = 0;
        for tree in &trees {
            if read == TREES_READ {
                break;
            }
            if in_commits.contains_key(*tree) || subtrees.contains(*tree) {
                continue;
            }
            if cancelled() {
                return Err(Error::Cancelled);
            }
            read += 1;
            let Ok(listed) = git.run(&command(&["ls-tree", "-r", "-t", "-z", tree])) else {
                continue;
            };
            for record in listed.stdout_lossy().split('\0') {
                let Some((meta, path)) = record.split_once('\t') else {
                    continue;
                };
                let mut fields = meta.split(' ');
                match (fields.next(), fields.next(), fields.next()) {
                    (Some(_), Some("blob"), Some(oid)) => name_blob(&mut names, oid, path),
                    (Some(_), Some("tree"), Some(oid)) => {
                        subtrees.insert(oid.to_owned());
                    }
                    _ => {}
                }
            }
        }
        let mut blobs: Vec<String> = blobs.into_iter().map(str::to_owned).collect();
        if no_refs {
            // Nothing else reaches them, except the index.
            let staged: HashSet<String> = git
                .run(&command(&["ls-files", "-s", "-z"]))
                .map_or_default(|listed| {
                    listed
                        .stdout_lossy()
                        .split('\0')
                        .filter_map(|record| record.split(' ').nth(1).map(str::to_owned))
                        .collect()
                });
            let known: HashSet<String> = blobs.iter().cloned().collect();
            let mut more: Vec<String> = names
                .keys()
                .filter(|oid| {
                    !known.contains(*oid)
                        && !staged.contains(*oid)
                        && !in_commits.contains_key(*oid)
                })
                .cloned()
                .collect();
            more.sort_unstable();
            blobs.extend(more);
        }
        blobs.retain(|oid| !leftovers.contains(oid));
        if blobs.is_empty() {
            return Ok(LostFiles::default());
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
                let from_commit = in_commits.get(oid);
                Some(LostFile {
                    oid: Oid::new(oid),
                    size,
                    time,
                    name: names
                        .get(oid)
                        .or(from_commit)
                        .filter(|name| !name.is_empty())
                        .cloned(),
                    from_commit: from_commit.is_some(),
                    preview: None,
                    binary: false,
                })
            })
            .collect();
        // Files only staged or saved first, then lost commits' files, which
        // a pruned remote branch can bring in numbers.
        files.sort_by(|a, b| {
            a.from_commit
                .cmp(&b.from_commit)
                .then_with(|| b.time.cmp(&a.time))
                .then_with(|| a.name.cmp(&b.name))
        });
        let mut total = files.len();
        files.truncate(LISTED);
        if cancelled() {
            return Err(Error::Cancelled);
        }
        // One read for every preview.
        let previewed: Vec<&str> = files
            .iter()
            .filter(|file| file.size <= PREVIEW_UP_TO)
            .map(|file| file.oid.as_str())
            .collect();
        if !previewed.is_empty() {
            let output =
                git.run(&command(&["cat-file", "--batch"]).stdin(previewed.join("\n") + "\n"))?;
            let mut contents: HashMap<String, (Option<String>, bool)> = HashMap::new();
            // A conflicted merge, rebase or cherry-pick's own result isn't
            // lost work, nor is a merge Bonsai tried out.
            let mut conflicted: HashSet<String> = HashSet::new();
            let mut rest: &[u8] = &output.stdout;
            while let Some(end) = rest.iter().position(|&b| b == b'\n') {
                let header = String::from_utf8_lossy(&rest[..end]).into_owned();
                rest = &rest[end + 1..];
                let mut fields = header.split(' ');
                let (Some(oid), Some(_), Some(size)) =
                    (fields.next(), fields.next(), fields.next())
                else {
                    continue;
                };
                let Ok(size) = size.parse::<usize>() else {
                    continue;
                };
                let Some(content) = rest.get(..size) else {
                    break;
                };
                if has_conflict_markers(&String::from_utf8_lossy(content)) {
                    conflicted.insert(oid.to_owned());
                } else {
                    contents.insert(oid.to_owned(), preview_of(content));
                }
                rest = rest.get(size + 1..).unwrap_or_default();
            }
            for file in &mut files {
                if let Some((preview, binary)) = contents.remove(file.oid.as_str()) {
                    file.preview = preview;
                    file.binary = binary;
                }
            }
            total -= conflicted.len();
            files.retain(|file| !conflicted.contains(file.oid.as_str()));
        }
        Ok(LostFiles { files, total })
    }

    /// Writes a lost file's contents to `destination`, replacing what's
    /// there. With its `name`, Git's filters for that path apply, so an
    /// LFS file or one with line-ending conversion comes back as it was in
    /// the working tree.
    ///
    /// # Errors
    /// When `oid` isn't a full object id, the contents are gone, or the
    /// file can't be written.
    pub fn save_lost_file(&self, oid: &Oid, name: Option<&str>, destination: &Path) -> Result<()> {
        let hex = oid.as_str();
        if !matches!(hex.len(), 40 | 64) || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::Refused(format!("{oid} isn't a file Git stored.")));
        }
        let git = self.git();
        let read = |args: &[&str]| {
            git.run(
                &git.command(args)
                    .cwd(self.root())
                    .env("GIT_NO_LAZY_FETCH", "1"),
            )
        };
        let filtered = name
            .and_then(|name| read(&["cat-file", "--filters", &format!("--path={name}"), hex]).ok());
        let content = match filtered {
            Some(content) => content,
            None => read(&["cat-file", "blob", hex])?,
        };
        let io = |source| Error::Io {
            path: destination.to_owned(),
            source,
        };
        // Written next to it first, so a failure leaves nothing half done.
        let temporary = destination.with_file_name(format!(
            ".{}.bonsai-{}",
            destination
                .file_name()
                .map_or_else(|| "lost".into(), |n| n.to_string_lossy()),
            std::process::id()
        ));
        let written = std::fs::write(&temporary, &content.stdout)
            .and_then(|()| std::fs::rename(&temporary, destination));
        if written.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        written.map_err(io)
    }
}

#[cfg(test)]
mod tests {
    use super::has_conflict_markers;

    #[test]
    fn tells_conflict_markers() {
        assert!(has_conflict_markers(
            "a\n<<<<<<< HEAD\nb\n=======\nc\n>>>>>>> other\n"
        ));
        assert!(!has_conflict_markers(">>>>>>> other\n<<<<<<< HEAD\n"));
        assert!(!has_conflict_markers("<<<<<<<< not one\n"));
    }
}

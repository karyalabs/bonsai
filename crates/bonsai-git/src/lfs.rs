//! Git LFS: large files stored outside the repository, with a small pointer
//! committed in their place (CONTEXT.md: LFS).

use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
};

use crate::{Error, Repository, Result};

/// A staged file, as `ls-files -s` lists it.
struct IndexEntry {
    mode: String,
    oid: String,
    path: PathBuf,
}

/// A file locked on the LFS server, so others can't push changes to it
/// until it's unlocked (CONTEXT.md: LFS lock).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LfsLock {
    pub id: String,
    pub path: String,
    /// Who holds the lock, as the server names them.
    pub owner: String,
    /// RFC 3339, such as `2026-12-01T10:00:00Z`.
    pub locked_at: String,
}

#[derive(serde::Deserialize)]
struct LockJson {
    id: String,
    path: String,
    #[serde(default)]
    owner: Option<OwnerJson>,
    #[serde(default)]
    locked_at: String,
}

#[derive(serde::Deserialize)]
struct OwnerJson {
    name: String,
}

/// Reads `git lfs locks --json` (or `lock --json`) output, sorted by path.
pub fn parse_lfs_locks(json: &str) -> Result<Vec<LfsLock>> {
    let locks: Vec<LockJson> = serde_json::from_str(json.trim()).map_err(|error| {
        Error::Refused(format!("Git LFS sent locks Bonsai can't read: {error}"))
    })?;
    let mut locks: Vec<LfsLock> = locks
        .into_iter()
        .map(|lock| LfsLock {
            id: lock.id,
            path: lock.path,
            owner: lock.owner.map_or_default(|o| o.name),
            locked_at: lock.locked_at,
        })
        .collect();
    locks.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(locks)
}

/// The pointer Git LFS commits instead of a file's contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LfsPointer {
    /// The SHA-256 of the contents, in hex.
    pub oid: String,
    pub size: u64,
}

impl LfsPointer {
    /// The first characters of the hash, for display.
    #[must_use]
    pub fn short(&self) -> &str {
        &self.oid[..self.oid.len().min(10)]
    }
}

/// Reads a pointer file's text, or `None` when it isn't one.
#[must_use]
pub fn parse_lfs_pointer(text: &str) -> Option<LfsPointer> {
    let mut lines = text.lines();
    if !lines
        .next()?
        .starts_with("version https://git-lfs.github.com/spec/")
    {
        return None;
    }
    let mut oid = None;
    let mut size = None;
    for line in lines {
        if let Some(hash) = line.strip_prefix("oid sha256:") {
            oid = Some(hash.trim().to_owned());
        } else if let Some(bytes) = line.strip_prefix("size ") {
            size = bytes.trim().parse().ok();
        }
    }
    Some(LfsPointer {
        oid: oid?,
        size: size?,
    })
}

/// The pointers on each side of a one-file patch, when either side is an
/// LFS pointer. `None` for an ordinary file.
#[must_use]
pub fn parse_lfs_patch(patch: &str) -> Option<(Option<LfsPointer>, Option<LfsPointer>)> {
    let mut old = String::new();
    let mut new = String::new();
    let mut in_hunk = false;
    for line in patch.lines() {
        if line.starts_with("@@") {
            in_hunk = true;
            continue;
        }
        if !in_hunk || line.starts_with('\\') {
            continue;
        }
        let (side, text) = line.split_at(line.len().min(1));
        match side {
            " " => {
                old.push_str(text);
                old.push('\n');
                new.push_str(text);
                new.push('\n');
            }
            "-" => {
                old.push_str(text);
                old.push('\n');
            }
            "+" => {
                new.push_str(text);
                new.push('\n');
            }
            _ => in_hunk = false,
        }
    }
    let before = parse_lfs_pointer(&old);
    let after = parse_lfs_pointer(&new);
    (before.is_some() || after.is_some()).then_some((before, after))
}

/// The patterns `.gitattributes` stores with Git LFS, such as `*.psd`.
#[must_use]
pub fn lfs_patterns(gitattributes: &str) -> Vec<String> {
    gitattributes
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let pattern = words.next()?;
            words
                .any(|attribute| attribute == "filter=lfs")
                .then(|| pattern.to_owned())
        })
        .collect()
}

/// The pattern that tracks every file with `path`'s extension, such as
/// `*.psd`, or the path itself when it has none.
#[must_use]
pub fn lfs_pattern_for(path: &Path, all_of_type: bool) -> String {
    match path.extension().and_then(|e| e.to_str()) {
        Some(extension) if all_of_type => format!("*.{extension}"),
        _ => path.to_string_lossy().replace(' ', "[[:space:]]"),
    }
}

/// What Git LFS keeps on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LfsStorage {
    pub files: usize,
    pub bytes: u64,
    /// How many files `git lfs prune` would delete, and their size as it
    /// says it, such as `400 KB`.
    pub prunable: usize,
    pub prunable_size: String,
}

/// Reads `prune: 2 files would be pruned (400 KB), done.` from a dry run.
#[must_use]
pub fn parse_prune_dry_run(text: &str) -> (usize, String) {
    text.lines()
        .find_map(|line| {
            let rest = line.trim().strip_prefix("prune: ")?;
            let (count, rest) = rest.split_once(' ')?;
            let rest = rest
                .strip_prefix("files would be pruned (")
                .or_else(|| rest.strip_prefix("file would be pruned ("))?;
            let (size, _) = rest.split_once(')')?;
            Some((count.parse().ok()?, size.to_owned()))
        })
        .unwrap_or((0, String::new()))
}

/// How many files a folder holds, at any depth, and their total size.
fn dir_size(dir: &Path) -> (usize, u64) {
    let mut files = 0;
    let mut bytes = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                files += 1;
                bytes += entry.metadata().map_or(0, |m| m.len());
            }
        }
    }
    (files, bytes)
}

impl Repository {
    fn lfs_git<I, S>(&self, args: I) -> Result<crate::Output>
    where
        I: IntoIterator<Item = S>,
        S: Into<std::ffi::OsString>,
    {
        self.git().run(&self.git().command(args).cwd(self.root()))
    }

    /// The installed Git LFS version, such as `3.4.1`, or `None` when it
    /// isn't installed.
    #[must_use]
    pub fn lfs_version(&self) -> Option<String> {
        let output = self
            .git()
            .run_unchecked(&self.git().command(["lfs", "version"]).cwd(self.root()))
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = output.stdout_lossy();
        let version = text.split_whitespace().next()?.strip_prefix("git-lfs/")?;
        Some(version.to_owned())
    }

    /// The patterns the root `.gitattributes` stores with Git LFS.
    pub fn lfs_tracked(&self) -> Result<Vec<String>> {
        let path = self.root().join(".gitattributes");
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(lfs_patterns(&text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(source) => Err(Error::Io { path, source }),
        }
    }

    fn require_lfs(&self) -> Result<()> {
        if self.lfs_version().is_none() {
            return Err(Error::Refused(
                "Git LFS isn't installed. Install it with `brew install git-lfs`, then try again."
                    .into(),
            ));
        }
        Ok(())
    }

    /// Stores files matching `pattern` with Git LFS from now on: sets up
    /// LFS in this repository if needed and adds the pattern to
    /// `.gitattributes`, staged and ready to commit. Files already
    /// committed stay as they are in history until they change.
    pub fn lfs_track(&self, pattern: &str) -> Result<()> {
        self.require_lfs()?;
        self.lfs_git(["lfs", "install", "--local"])?;
        self.lfs_git(["lfs", "track", "--", pattern])?;
        self.lfs_git(["add", "--", ".gitattributes"])?;
        Ok(())
    }

    /// Stops storing files matching `pattern` with Git LFS, staging the
    /// change to `.gitattributes`.
    pub fn lfs_untrack(&self, pattern: &str) -> Result<()> {
        self.require_lfs()?;
        self.lfs_git(["lfs", "untrack", "--", pattern])?;
        self.lfs_git(["add", "--", ".gitattributes"])?;
        Ok(())
    }

    /// Staged files that `.gitattributes` stores with Git LFS but whose
    /// staged version is still the whole file, not an LFS pointer: those
    /// committed before their pattern was added. They show as changed
    /// until converted ([`Self::lfs_store_committed`]). Empty files, and
    /// files left out of a sparse checkout or marked unchanged, are left
    /// out.
    pub fn lfs_not_stored(&self) -> Result<Vec<PathBuf>> {
        Ok(self
            .lfs_unconverted()?
            .into_iter()
            .map(|entry| entry.path)
            .collect())
    }

    fn lfs_unconverted(&self) -> Result<Vec<IndexEntry>> {
        let pathspec = ":(attr:filter=lfs)";
        let listed = self
            .lfs_git(["ls-files", "-s", "-z", "--", pathspec])?
            .stdout;
        // `-v` tags skip-worktree entries `S` and assume-unchanged ones in
        // lowercase; rewriting those entries would drop the flags.
        let tagged = self
            .lfs_git(["ls-files", "-v", "-z", "--", pathspec])?
            .stdout;
        let flagged: std::collections::HashSet<&[u8]> = tagged
            .split(|&b| b == 0)
            .filter_map(|entry| {
                let (&tag, rest) = entry.split_first()?;
                (tag == b'S' || tag.is_ascii_lowercase()).then(|| rest.get(1..).unwrap_or_default())
            })
            .collect();
        let mut entries: Vec<IndexEntry> = listed
            .split(|&b| b == 0)
            .filter_map(|entry| {
                let tab = entry.iter().position(|&b| b == b'\t')?;
                let (meta, path) = (std::str::from_utf8(&entry[..tab]).ok()?, &entry[tab + 1..]);
                let mut fields = meta.split(' ');
                let (mode, oid, stage) = (fields.next()?, fields.next()?, fields.next()?);
                // Regular files only, not mid-conflict, without flags.
                (mode.starts_with("100") && stage == "0" && !flagged.contains(path)).then(|| {
                    IndexEntry {
                        mode: mode.to_owned(),
                        oid: oid.to_owned(),
                        path: crate::purge::bytes_to_path(path),
                    }
                })
            })
            .collect();
        if entries.is_empty() {
            return Ok(entries);
        }
        let mut oids = String::new();
        for entry in &entries {
            let _ = writeln!(oids, "{}", entry.oid);
        }
        let sizes = self.git().run(
            &self
                .git()
                .command(["cat-file", "--batch-check=%(objectsize)"])
                .cwd(self.root())
                .stdin(oids.into_bytes()),
        )?;
        let sizes: Vec<u64> = sizes
            .stdout_lossy()
            .lines()
            .map(|size| size.trim().parse().unwrap_or(u64::MAX))
            .collect();
        // Empty files stay empty in Git LFS. A pointer is under 1 KB; read
        // those small blobs in one go to tell pointers from small files.
        let mut small = String::new();
        for (entry, size) in entries.iter().zip(&sizes) {
            if (1..1024).contains(size) {
                let _ = writeln!(small, "{}", entry.oid);
            }
        }
        let mut pointers = std::collections::HashSet::new();
        if !small.is_empty() {
            let blobs = self.git().run(
                &self
                    .git()
                    .command(["cat-file", "--batch"])
                    .cwd(self.root())
                    .stdin(small.into_bytes()),
            )?;
            let mut rest = blobs.stdout.as_slice();
            while let Some(end) = rest.iter().position(|&b| b == b'\n') {
                let header = String::from_utf8_lossy(&rest[..end]).into_owned();
                let mut parts = header.split(' ');
                let (Some(oid), Some(_), Some(size)) = (parts.next(), parts.next(), parts.next())
                else {
                    break;
                };
                let size: usize = size.parse().unwrap_or_default();
                let body = rest.get(end + 1..end + 1 + size).unwrap_or_default();
                if parse_lfs_pointer(&String::from_utf8_lossy(body)).is_some() {
                    pointers.insert(oid.to_owned());
                }
                rest = rest.get(end + 2 + size..).unwrap_or_default();
            }
        }
        let mut index = 0;
        entries.retain(|entry| {
            let size = sizes.get(index).copied().unwrap_or_default();
            index += 1;
            size > 0 && !pointers.contains(&entry.oid)
        });
        Ok(entries)
    }

    /// Stores these already committed files with Git LFS: each staged
    /// version goes through Git LFS and is staged again as a pointer, ready
    /// to commit. Edits in the work tree stay unstaged. Earlier commits
    /// keep their copies; only a history rewrite removes those. Paths that
    /// don't need it are skipped.
    ///
    /// # Errors
    /// When Git LFS isn't set up to store a file; nothing is staged then.
    pub fn lfs_store_committed(&self, paths: &[PathBuf]) -> Result<()> {
        self.require_lfs()?;
        let wanted: std::collections::HashSet<&PathBuf> = paths.iter().collect();
        let entries: Vec<IndexEntry> = self
            .lfs_unconverted()?
            .into_iter()
            .filter(|entry| wanted.contains(&entry.path))
            .collect();
        if entries.is_empty() {
            return Ok(());
        }
        // A clone may never have run it, and without the filter Git would
        // hand the file back unchanged.
        self.lfs_git(["lfs", "install", "--local"])?;
        let mut info: Vec<u8> = Vec::new();
        for entry in entries {
            // The staged version goes to a file, not memory: these are the
            // large ones.
            let written = self.git().run(
                &self
                    .git()
                    .command([
                        std::ffi::OsString::from("checkout-index"),
                        "--temp".into(),
                        "-z".into(),
                        "--".into(),
                        entry.path.as_os_str().to_owned(),
                    ])
                    .cwd(self.root()),
            )?;
            let temporary = written
                .stdout
                .split(|&b| b == b'\t')
                .next()
                .map(crate::purge::bytes_to_path)
                .ok_or_else(|| Error::Parse("checkout-index --temp".to_owned()))?;
            let temporary = self.root().join(temporary);
            let mut path_arg = std::ffi::OsString::from("--path=");
            path_arg.push(&entry.path);
            // With --path, Git runs the file through its filters, so Git LFS
            // stores the content and gives back the pointer.
            let pointer = self.git().run(
                &self
                    .git()
                    .command([
                        std::ffi::OsString::from("hash-object"),
                        "-w".into(),
                        path_arg,
                        "--".into(),
                        temporary.as_os_str().to_owned(),
                    ])
                    .cwd(self.root()),
            );
            let _ = std::fs::remove_file(&temporary);
            let pointer = pointer?.stdout_lossy().trim().to_owned();
            let stored = pointer != entry.oid
                && self
                    .lfs_git(["cat-file", "blob", pointer.as_str()])
                    .is_ok_and(|blob| parse_lfs_pointer(&blob.stdout_lossy()).is_some());
            if !stored {
                return Err(Error::Refused(format!(
                    "Git LFS didn't store {}. Check that Git LFS is set up for this repository.",
                    entry.path.display()
                )));
            }
            info.extend_from_slice(format!("{} {pointer} 0\t", entry.mode).as_bytes());
            info.extend_from_slice(entry.path.as_os_str().as_encoded_bytes());
            info.push(0);
        }
        self.git().run(
            &self
                .git()
                .command(["update-index", "-z", "--index-info"])
                .cwd(self.root())
                .stdin(info),
        )?;
        Ok(())
    }

    /// Each blob's size, and its LFS pointer when it is one, read in one
    /// go; `None` for a blob Git doesn't have, such as a work-tree side of
    /// a diff, or a name that isn't a blob's.
    #[must_use]
    pub fn blobs_lfs_pointers(&self, oids: &[&str]) -> Vec<Option<(u64, Option<LfsPointer>)>> {
        let valid = |oid: &str| !oid.is_empty() && oid.bytes().all(|b| b.is_ascii_hexdigit());
        let mut input = String::new();
        for oid in oids.iter().filter(|oid| valid(oid)) {
            let _ = writeln!(input, "{oid}");
        }
        let output = if input.is_empty() {
            Vec::new()
        } else {
            self.git()
                .run_unchecked(
                    &self
                        .git()
                        .command(["cat-file", "--batch"])
                        .cwd(self.root())
                        .stdin(input.into_bytes()),
                )
                .map_or_default(|output| output.stdout)
        };
        let mut rest = output.as_slice();
        oids.iter()
            .map(|oid| {
                if !valid(oid) {
                    return None;
                }
                let end = rest.iter().position(|&b| b == b'\n')?;
                let header = String::from_utf8_lossy(&rest[..end]).into_owned();
                let mut parts = header.split(' ');
                let (Some(_), Some(kind)) = (parts.next(), parts.next()) else {
                    rest = &rest[end + 1..];
                    return None;
                };
                let Some(size) = parts.next().and_then(|s| s.parse::<usize>().ok()) else {
                    // `<oid> missing` or `ambiguous`: no body follows.
                    rest = &rest[end + 1..];
                    return None;
                };
                let body = rest.get(end + 1..end + 1 + size).unwrap_or_default();
                rest = rest.get(end + 2 + size..).unwrap_or_default();
                if kind != "blob" {
                    return None;
                }
                let pointer = (1..1024)
                    .contains(&size)
                    .then(|| parse_lfs_pointer(&String::from_utf8_lossy(body)))
                    .flatten();
                Some((size as u64, pointer))
            })
            .collect()
    }

    /// The LFS pointer Git LFS would make for `path` in the work tree,
    /// without storing it; `None` unless `.gitattributes` stores it with
    /// Git LFS.
    #[must_use]
    pub fn lfs_pointer_for_file(&self, path: &Path) -> Option<LfsPointer> {
        let attribute = self
            .lfs_git([
                std::ffi::OsString::from("check-attr"),
                "filter".into(),
                "--".into(),
                path.as_os_str().to_owned(),
            ])
            .ok()?
            .stdout_lossy();
        if !attribute.trim_end().ends_with(": filter: lfs") {
            return None;
        }
        let mut file = std::ffi::OsString::from("--file=");
        file.push(self.root().join(path));
        let output = self
            .git()
            .run_unchecked(
                &self
                    .git()
                    .command([std::ffi::OsString::from("lfs"), "pointer".into(), file])
                    .cwd(self.root()),
            )
            .ok()?;
        let text = output.stdout_lossy();
        let start = text.find("version ")?;
        parse_lfs_pointer(&text[start..])
    }

    /// How much room Git LFS files take here, and how many of them a prune
    /// could free; `None` when the repository keeps no LFS files or Git
    /// LFS isn't installed. Reads only this computer: the server is asked
    /// when pruning.
    ///
    /// # Errors
    /// When Git LFS can't work out what to keep.
    pub fn lfs_storage(&self) -> Result<Option<LfsStorage>> {
        if self.lfs_version().is_none() {
            return Ok(None);
        }
        let env = self.lfs_git(["lfs", "env"])?;
        let Some(dir) = env
            .stdout_lossy()
            .lines()
            .find_map(|line| line.strip_prefix("LocalMediaDir="))
            .map(|dir| std::path::PathBuf::from(dir.trim()))
        else {
            return Ok(None);
        };
        let (files, bytes) = dir_size(&dir);
        if files == 0 {
            return Ok(None);
        }
        // Only this computer: no asking the server, even when
        // lfs.pruneVerifyRemoteAlways is set (Git LFS before 3.0 has no
        // --no-verify-remote, and never asks unless told to).
        let dry_run = |extra: &[&str]| {
            let mut args = vec!["lfs", "prune", "--dry-run"];
            args.extend_from_slice(extra);
            self.git()
                .run(&self.git().command(args).env("LC_ALL", "C").cwd(self.root()))
        };
        let dry = dry_run(&["--no-verify-remote"]).or_else(|_| dry_run(&[]))?;
        let (prunable, prunable_size) = parse_prune_dry_run(&dry.stdout_lossy());
        Ok(Some(LfsStorage {
            files,
            bytes,
            prunable,
            prunable_size,
        }))
    }

    /// Deletes local copies of LFS files that only old, pushed commits
    /// use (`git lfs prune --verify-remote`): files of recent commits,
    /// unpushed ones, stashes and other worktrees stay, and each file is
    /// checked to be on the server first.
    ///
    /// # Errors
    /// When the server can't be reached or lacks a file, in which case
    /// nothing is deleted.
    pub fn lfs_prune(&self, cancel: Option<crate::CancelToken>) -> Result<()> {
        self.require_lfs()?;
        self.network(
            ["lfs", "prune", "--verify-remote"]
                .map(std::ffi::OsString::from)
                .to_vec(),
            None,
            cancel,
        )
    }

    /// Downloads the LFS files the checked-out commit needs.
    pub fn lfs_pull(&self) -> Result<()> {
        self.require_lfs()?;
        self.lfs_git(["lfs", "pull"])?;
        Ok(())
    }

    /// The files locked on the LFS server, by anyone.
    pub fn lfs_locks(&self) -> Result<Vec<LfsLock>> {
        self.require_lfs()?;
        let output = self.lfs_git(["lfs", "locks", "--json"])?;
        let locks = parse_lfs_locks(&output.stdout_lossy())?;
        if locks.is_empty() {
            // Git LFS 3.4 prints `[]` and succeeds when it can't reach the
            // server with --json; without it, it reports the error.
            self.lfs_git(["lfs", "locks"])?;
        }
        Ok(locks)
    }

    /// Locks `path` on the LFS server so only you can push changes to it.
    pub fn lfs_lock(&self, path: &str) -> Result<()> {
        self.require_lfs()?;
        self.lfs_git(["lfs", "lock", "--json", "--", path])?;
        Ok(())
    }

    /// Releases `lock`. Without `force` Git LFS refuses a file with
    /// uncommitted changes, or a lock someone else holds; with it, the
    /// server decides whether you may break the lock.
    pub fn lfs_unlock(&self, lock: &LfsLock, force: bool) -> Result<()> {
        self.require_lfs()?;
        let mut args = vec!["lfs", "unlock", "--json", "--id", lock.id.as_str()];
        if force {
            args.push("--force");
        }
        self.lfs_git(args)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POINTER: &str = "version https://git-lfs.github.com/spec/v1\noid sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\nsize 3\n";

    #[test]
    fn reads_pointers_and_ignores_other_text() {
        let pointer = parse_lfs_pointer(POINTER).unwrap();
        assert_eq!(pointer.size, 3);
        assert_eq!(pointer.short(), "ba7816bf8f");
        assert_eq!(parse_lfs_pointer("hello\n"), None);
    }

    #[test]
    fn reads_both_sides_of_a_pointer_patch() {
        let patch = "diff --git a/a.psd b/a.psd\nindex 80d7d50..9a95d3b 100644\n--- a/a.psd\n+++ b/a.psd\n@@ -1,3 +1,3 @@\n version https://git-lfs.github.com/spec/v1\n-oid sha256:aaaa\n-size 3\n+oid sha256:bbbb\n+size 6\n";
        let (before, after) = parse_lfs_patch(patch).unwrap();
        assert_eq!(before.unwrap().size, 3);
        let after = after.unwrap();
        assert_eq!(after.oid, "bbbb");
        assert_eq!(after.size, 6);
        let added = "--- /dev/null\n+++ b/a.psd\n@@ -0,0 +1,3 @@\n+version https://git-lfs.github.com/spec/v1\n+oid sha256:cccc\n+size 9\n";
        let (before, after) = parse_lfs_patch(added).unwrap();
        assert_eq!(before, None);
        assert_eq!(after.unwrap().size, 9);
        assert_eq!(parse_lfs_patch("@@ -1 +1 @@\n-old\n+new\n"), None);
    }

    #[test]
    fn finds_lfs_patterns_and_suggests_them() {
        let attributes = "# art\n*.psd filter=lfs diff=lfs merge=lfs -text\n*.txt text\nassets/big.bin filter=lfs diff=lfs merge=lfs -text\n";
        assert_eq!(lfs_patterns(attributes), ["*.psd", "assets/big.bin"]);
        assert_eq!(lfs_pattern_for(Path::new("art/cover.psd"), true), "*.psd");
        assert_eq!(
            lfs_pattern_for(Path::new("art/my cover.psd"), false),
            "art/my[[:space:]]cover.psd"
        );
    }
}

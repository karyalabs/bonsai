//! Local history: quiet snapshots of uncommitted work, so it can come back
//! after an editor overwrote a file, or a `checkout -- .` or `reset
//! --hard` in Terminal threw it away.
//!
//! Each snapshot is a parentless commit under
//! `refs/bonsai/history/<worktree>/<epoch>`: the index plus the work tree
//! version of every changed and untracked file Git doesn't ignore, built
//! in a scratch index so the real one is never touched. Files over
//! [`LARGEST`], files with a filter (such as Git LFS) and nested
//! repositories are left out, and named in the message.

use std::path::{Path, PathBuf};

use crate::{Error, Oid, Repository, Result};

/// Where snapshots live; each worktree has its own folder.
pub const HISTORY_REFS: &str = "refs/bonsai/history/";

/// Files bigger than this aren't kept.
pub const LARGEST: u64 = 1024 * 1024;

/// A snapshot isn't taken with more changed files than this.
pub const MOST_FILES: usize = 2000;

/// How many snapshots each worktree keeps.
pub const KEEP: usize = 100;

/// How long snapshots are kept.
pub const KEEP_SECONDS: i64 = 7 * 24 * 60 * 60;

/// Paths a purge took out of history, which snapshots never keep again,
/// one Git pathspec per line.
const EXCLUDE_FILE: &str = "bonsai-history-exclude";

/// The scratch index's name in the Git folder; the watcher ignores it.
pub const SCRATCH_PREFIX: &str = "bonsai-history-";

/// One snapshot of uncommitted work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalSnapshot {
    pub reference: String,
    pub oid: Oid,
    /// Seconds since the Unix epoch.
    pub time: i64,
    /// The commit HEAD was on, if any.
    pub head: Option<Oid>,
    /// The branch HEAD was on, if any.
    pub branch: Option<String>,
    /// Changed files that weren't kept: too big, filtered or nested.
    pub skipped: Vec<String>,
}

/// How a file in a snapshot differs from the commit HEAD was on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotChange {
    Added,
    Modified,
    Deleted,
}

/// A file a snapshot changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotFile {
    pub path: String,
    pub change: SnapshotChange,
}

impl Repository {
    /// This worktree's folder under [`HISTORY_REFS`].
    fn history_dir(&self) -> String {
        let name = if self.git_dir() == self.common_dir() {
            "main".to_owned()
        } else {
            self.git_dir()
                .file_name()
                .map_or_else(|| "main".to_owned(), |n| n.to_string_lossy().into_owned())
        };
        let name: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        format!("{HISTORY_REFS}{name}/")
    }

    /// Whether local history is on for this repository
    /// (`bonsai.localHistory`, on unless set to false).
    #[must_use]
    pub fn local_history_enabled(&self) -> bool {
        let output = self.git().without_log().run_unchecked(
            &self
                .git()
                .command(["config", "--type=bool", "bonsai.localHistory"])
                .cwd(self.root()),
        );
        !output.is_ok_and(|o| o.status.success() && o.stdout_lossy().trim() == "false")
    }

    /// Snapshots the work tree when it differs from HEAD and the last
    /// snapshot. `changed` are the paths `git status` reports: changed,
    /// conflicted and untracked (a folder for an untracked folder).
    /// Returns the new snapshot, or `None` when there was nothing new.
    ///
    /// # Errors
    /// When Git fails.
    pub fn take_local_snapshot(
        &self,
        changed: &[PathBuf],
        now: i64,
    ) -> Result<Option<LocalSnapshot>> {
        let Some(work_dir) = self.work_dir().map(Path::to_path_buf) else {
            return Ok(None);
        };
        let git = self.git().without_log();
        let excluded = self.history_excludes();
        let mut files: Vec<String> = Vec::new();
        for path in changed {
            let text = path.to_string_lossy().replace('\\', "/");
            if text.ends_with('/') || work_dir.join(path).is_dir() {
                // An untracked folder: what's in it, leaving out nested
                // repositories (shown with a trailing slash).
                let listed = git.run(
                    &git.command([
                        "ls-files",
                        "-z",
                        "--others",
                        "--exclude-standard",
                        "--",
                        &text,
                    ])
                    .cwd(self.root()),
                )?;
                files.extend(
                    listed
                        .stdout
                        .split(|b| *b == 0)
                        .filter(|p| !p.is_empty() && !p.ends_with(b"/"))
                        .map(|p| String::from_utf8_lossy(p).into_owned()),
                );
            } else {
                files.push(text);
            }
        }
        files.sort();
        files.dedup();
        files.retain(|f| {
            !excluded
                .iter()
                .any(|e| f == e || f.starts_with(&format!("{e}/")))
        });
        if files.is_empty() || files.len() > MOST_FILES {
            return Ok(None);
        }
        let filtered = self.filtered_paths(&files)?;
        let mut kept = Vec::new();
        let mut skipped = Vec::new();
        for file in files {
            let keep = !filtered.contains(&file)
                && match std::fs::symlink_metadata(work_dir.join(&file)) {
                    // Deleted: the snapshot records that.
                    Err(_) => true,
                    Ok(meta) => {
                        meta.file_type().is_symlink() || (meta.is_file() && meta.len() <= LARGEST)
                    }
                };
            if keep {
                kept.push(file);
            } else {
                skipped.push(file);
            }
        }
        if kept.is_empty() {
            return Ok(None);
        }

        let index = self
            .git_dir()
            .join(format!("{SCRATCH_PREFIX}{}.index", std::process::id()));
        let real = self.git_dir().join("index");
        if real.exists() {
            std::fs::copy(&real, &index).map_err(|source| Error::Io {
                path: index.clone(),
                source,
            })?;
        }
        let result = self.write_snapshot(&index, &kept, &skipped, now);
        let _ = std::fs::remove_file(&index);
        let _ = std::fs::remove_file(index.with_extension("index.lock"));
        result
    }

    fn write_snapshot(
        &self,
        index: &Path,
        kept: &[String],
        skipped: &[String],
        now: i64,
    ) -> Result<Option<LocalSnapshot>> {
        let git = self.git().without_log();
        let with_index = |args: &[&str]| {
            let mut full = vec![
                "-c",
                "core.splitIndex=false",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.untrackedCache=false",
            ];
            full.extend_from_slice(args);
            git.command(full)
                .cwd(self.root())
                .env("GIT_INDEX_FILE", index.as_os_str())
        };
        let mut input = Vec::new();
        for path in kept {
            input.extend_from_slice(path.as_bytes());
            input.push(0);
        }
        git.run(&with_index(&["update-index", "-z", "--add", "--remove", "--stdin"]).stdin(input))?;
        let tree = git
            .run(&with_index(&["write-tree"]))?
            .stdout_lossy()
            .trim()
            .to_owned();

        let head = git
            .run_unchecked(
                &git.command(["rev-parse", "-q", "--verify", "HEAD^{commit}"])
                    .cwd(self.root()),
            )
            .ok()
            .filter(|o| o.status.success())
            .map(|o| o.stdout_lossy().trim().to_owned());
        let head_tree = git
            .run_unchecked(
                &git.command(["rev-parse", "-q", "--verify", "HEAD^{tree}"])
                    .cwd(self.root()),
            )
            .ok()
            .filter(|o| o.status.success())
            .map(|o| o.stdout_lossy().trim().to_owned());
        let last_tree = self.local_snapshots()?.first().and_then(|last| {
            git.run(
                &git.command(["rev-parse", &format!("{}^{{tree}}", last.oid)])
                    .cwd(self.root()),
            )
            .ok()
            .map(|o| o.stdout_lossy().trim().to_owned())
        });
        if head_tree.as_deref() == Some(tree.as_str())
            || last_tree.as_deref() == Some(tree.as_str())
        {
            return Ok(None);
        }
        let branch = git
            .run_unchecked(
                &git.command(["symbolic-ref", "-q", "--short", "HEAD"])
                    .cwd(self.root()),
            )
            .ok()
            .filter(|o| o.status.success())
            .map(|o| o.stdout_lossy().trim().to_owned());
        let mut message = String::from("Local history snapshot\n\n");
        if let Some(head) = &head {
            message.push_str("Head: ");
            message.push_str(head.as_str());
            message.push('\n');
        }
        if let Some(branch) = &branch {
            message.push_str("Branch: ");
            message.push_str(branch);
            message.push('\n');
        }
        for path in skipped {
            message.push_str("Skipped: ");
            message.push_str(path);
            message.push('\n');
        }
        let date = format!("@{now} +0000");
        let commit = git
            .run(
                &git.command(["commit-tree", &tree, "-F", "-"])
                    .cwd(self.root())
                    .env("GIT_AUTHOR_NAME", "Bonsai")
                    .env("GIT_AUTHOR_EMAIL", "bonsai@localhost")
                    .env("GIT_COMMITTER_NAME", "Bonsai")
                    .env("GIT_COMMITTER_EMAIL", "bonsai@localhost")
                    .env("GIT_AUTHOR_DATE", &date)
                    .env("GIT_COMMITTER_DATE", &date)
                    .stdin(message.into_bytes()),
            )?
            .stdout_lossy()
            .trim()
            .to_owned();
        // A second snapshot in the same second replaces the first.
        let reference = format!("{}{now:012}", self.history_dir());
        git.run(
            &git.command(["update-ref", &reference, &commit])
                .cwd(self.root()),
        )?;
        self.prune_local_history(now)?;
        Ok(Some(LocalSnapshot {
            reference,
            oid: Oid::new(commit),
            time: now,
            head: head.map(Oid::new),
            branch,
            skipped: skipped.to_vec(),
        }))
    }

    /// Of `files`, those with a `filter` attribute (such as Git LFS),
    /// whose clean filter shouldn't run on every snapshot.
    fn filtered_paths(&self, files: &[String]) -> Result<Vec<String>> {
        let git = self.git().without_log();
        let mut input = Vec::new();
        for file in files {
            input.extend_from_slice(file.as_bytes());
            input.push(0);
        }
        let output = git.run(
            &git.command(["check-attr", "-z", "--stdin", "filter"])
                .cwd(self.root())
                .stdin(input),
        )?;
        // path NUL attribute NUL value NUL, repeated.
        let fields: Vec<&[u8]> = output.stdout.split(|b| *b == 0).collect();
        Ok(fields
            .chunks(3)
            .filter(|c| c.len() == 3 && !matches!(c[2], b"unspecified" | b"unset" | b""))
            .map(|c| String::from_utf8_lossy(c[0]).into_owned())
            .collect())
    }

    /// This worktree's snapshots, newest first.
    ///
    /// # Errors
    /// When Git can't list them.
    pub fn local_snapshots(&self) -> Result<Vec<LocalSnapshot>> {
        let git = self.git().without_log();
        let output = git.run(
            &git.command([
                "for-each-ref",
                "--sort=-refname",
                "--format=%(refname)%00%(objectname)%00%(committerdate:unix)%00%(contents:body)%00%00",
                &self.history_dir(),
            ])
            .cwd(self.root()),
        )?;
        let text = output.stdout_lossy();
        Ok(text
            .split("\0\0")
            .filter_map(|record| {
                let record = record.trim_start_matches('\n');
                let mut fields = record.splitn(4, '\0');
                let (reference, oid, time, body) = (
                    fields.next()?,
                    fields.next()?,
                    fields.next()?,
                    fields.next().unwrap_or(""),
                );
                if reference.is_empty() {
                    return None;
                }
                let mut snapshot = LocalSnapshot {
                    reference: reference.to_owned(),
                    oid: Oid::new(oid),
                    time: time.trim().parse().ok()?,
                    head: None,
                    branch: None,
                    skipped: Vec::new(),
                };
                for line in body.lines() {
                    if let Some(head) = line.strip_prefix("Head: ") {
                        snapshot.head = Some(Oid::new(head.trim()));
                    } else if let Some(branch) = line.strip_prefix("Branch: ") {
                        snapshot.branch = Some(branch.trim().to_owned());
                    } else if let Some(path) = line.strip_prefix("Skipped: ") {
                        snapshot.skipped.push(path.to_owned());
                    }
                }
                Some(snapshot)
            })
            .collect())
    }

    /// The files a snapshot changed against the commit HEAD was on.
    ///
    /// # Errors
    /// When Git can't compare them.
    pub fn local_snapshot_files(&self, snapshot: &LocalSnapshot) -> Result<Vec<SnapshotFile>> {
        let git = self.git().without_log();
        // The empty tree, for a snapshot taken before the first commit.
        let empty = git
            .run(
                &git.command(["hash-object", "-t", "tree", "--stdin"])
                    .cwd(self.root())
                    .stdin(Vec::new()),
            )?
            .stdout_lossy()
            .trim()
            .to_owned();
        let base = snapshot
            .head
            .as_ref()
            .map_or(empty, |h| h.as_str().to_owned());
        let output = git.run(
            &git.command([
                "diff-tree",
                "-r",
                "-z",
                "--no-renames",
                "--name-status",
                &base,
                snapshot.oid.as_str(),
            ])
            .cwd(self.root()),
        )?;
        let fields: Vec<&[u8]> = output
            .stdout
            .split(|b| *b == 0)
            .filter(|f| !f.is_empty())
            .collect();
        Ok(fields
            .chunks(2)
            .filter(|c| c.len() == 2)
            .filter_map(|c| {
                let change = match c[0].first()? {
                    b'A' => SnapshotChange::Added,
                    b'D' => SnapshotChange::Deleted,
                    _ => SnapshotChange::Modified,
                };
                Some(SnapshotFile {
                    path: String::from_utf8_lossy(c[1]).into_owned(),
                    change,
                })
            })
            .collect())
    }

    /// Writes files back to the work tree as a snapshot has them; a file
    /// the snapshot doesn't have is removed. The index is left alone.
    ///
    /// # Errors
    /// When Git can't write a file.
    pub fn restore_from_snapshot(&self, snapshot: &LocalSnapshot, paths: &[String]) -> Result<()> {
        let Some(work_dir) = self.work_dir().map(Path::to_path_buf) else {
            return Err(Error::Refused(
                "This repository has no work tree.".to_owned(),
            ));
        };
        let git = self.git().without_log();
        let mut present = Vec::new();
        for path in paths {
            let in_snapshot = git
                .run_unchecked(
                    &git.command(["cat-file", "-e", &format!("{}:{path}", snapshot.oid)])
                        .cwd(self.root()),
                )
                .is_ok_and(|o| o.status.success());
            if in_snapshot {
                present.push(format!(":(literal){path}"));
            } else {
                let file = work_dir.join(path);
                if file.symlink_metadata().is_ok() {
                    std::fs::remove_file(&file)
                        .map_err(|source| Error::Io { path: file, source })?;
                }
            }
        }
        if present.is_empty() {
            return Ok(());
        }
        let mut args = vec![
            "restore".to_owned(),
            format!("--source={}", snapshot.oid),
            "--worktree".to_owned(),
            "--".to_owned(),
        ];
        args.extend(present);
        self.git().run(&self.git().command(args).cwd(self.root()))?;
        Ok(())
    }

    /// A file's text as a snapshot has it, for a preview: `None` when
    /// the snapshot doesn't have it, or it's binary or over 64 KB.
    ///
    /// # Errors
    /// When Git can't read it.
    pub fn local_snapshot_text(
        &self,
        snapshot: &LocalSnapshot,
        path: &str,
    ) -> Result<Option<String>> {
        let git = self.git().without_log();
        let spec = format!("{}:{path}", snapshot.oid);
        let size = git.run_unchecked(&git.command(["cat-file", "-s", &spec]).cwd(self.root()))?;
        if !size.status.success()
            || size
                .stdout_lossy()
                .trim()
                .parse::<u64>()
                .map_or(true, |n| n > 64 * 1024)
        {
            return Ok(None);
        }
        let blob = git.run(&git.command(["cat-file", "blob", &spec]).cwd(self.root()))?;
        if blob.stdout.contains(&0) {
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&blob.stdout).into_owned()))
    }

    /// Turns local history on or off for this repository
    /// (`bonsai.localHistory`); off also deletes its snapshots.
    ///
    /// # Errors
    /// When Git can't write the setting.
    pub fn set_local_history_enabled(&self, on: bool) -> Result<()> {
        let git = self.git();
        git.run(
            &git.command([
                "config",
                "--local",
                "bonsai.localHistory",
                if on { "true" } else { "false" },
            ])
            .cwd(self.root()),
        )?;
        if !on {
            self.forget_local_history(&[])?;
        }
        Ok(())
    }

    /// Drops snapshots over [`KEEP`] or older than [`KEEP_SECONDS`].
    ///
    /// # Errors
    /// When Git can't delete them.
    pub fn prune_local_history(&self, now: i64) -> Result<()> {
        let stale: Vec<String> = self
            .local_snapshots()?
            .into_iter()
            .enumerate()
            .filter(|(i, s)| *i >= KEEP || now - s.time > KEEP_SECONDS)
            .map(|(_, s)| s.reference)
            .collect();
        self.delete_refs(&stale)
    }

    fn delete_refs(&self, refs: &[String]) -> Result<()> {
        if refs.is_empty() {
            return Ok(());
        }
        let mut input = String::new();
        for reference in refs {
            input.push_str("delete ");
            input.push_str(reference);
            input.push('\n');
        }
        let git = self.git().without_log();
        git.run(
            &git.command(["update-ref", "--stdin"])
                .cwd(self.root())
                .stdin(input.into_bytes()),
        )?;
        Ok(())
    }

    /// Deletes every worktree's snapshots, and keeps `paths` out of later
    /// ones, after history was rewritten to take them out.
    ///
    /// # Errors
    /// When Git can't delete them.
    pub fn forget_local_history(&self, paths: &[String]) -> Result<()> {
        let git = self.git().without_log();
        let output = git.run(
            &git.command(["for-each-ref", "--format=%(refname)", HISTORY_REFS])
                .cwd(self.root()),
        )?;
        let refs: Vec<String> = output.stdout_lossy().lines().map(str::to_owned).collect();
        self.delete_refs(&refs)?;
        if !paths.is_empty() {
            let file = self.common_dir().join(EXCLUDE_FILE);
            let mut text = std::fs::read_to_string(&file).unwrap_or_default();
            for path in paths {
                if !text.lines().any(|line| line == path) {
                    text.push_str(path);
                    text.push('\n');
                }
            }
            std::fs::write(&file, text).map_err(|source| Error::Io { path: file, source })?;
        }
        Ok(())
    }

    /// Paths a purge took out, which snapshots leave out.
    fn history_excludes(&self) -> Vec<String> {
        std::fs::read_to_string(self.common_dir().join(EXCLUDE_FILE)).map_or_default(|text| {
            text.lines()
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()
        })
    }
}

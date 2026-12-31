//! Moving files already in history into Git LFS (`git lfs migrate
//! import`): every commit on every local branch and tag is rewritten so
//! the files are LFS pointers, after the same safety backup and checks as
//! a purge. It never pushes; the report says which remote branches a
//! force push replaces.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::{PurgeBlocker, RefChange, ref_changes};
use crate::{CancelToken, Error, Repository, Result};

/// Groups smaller than this in all are left out of the suggestions.
const SUGGEST_FROM: u64 = 1024 * 1024;

/// Files smaller than this are never suggested, and LFS pointers are
/// smaller.
const SMALLEST: u64 = 1024;

/// A kind is only suggested when one of its files is at least this big.
const LARGE_FILE: u64 = 256 * 1024;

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
    /// Whether HEAD is detached, which stops a move.
    pub detached: bool,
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
    /// Local branches and tags the move rewrote.
    pub refs: Vec<RefChange>,
    /// Remote branches to force push: each remote-tracking ref's commit,
    /// and the rewritten commit to push in its place.
    pub remote_updates: Vec<RefChange>,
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

/// One kind of file in history: the spellings its extension has, such as
/// `*.psd` and `*.PSD`, and its blob versions with their sizes.
#[derive(Default)]
struct Group {
    spellings: BTreeSet<String>,
    blobs: Vec<(String, u64)>,
}

/// Kinds of file in history, by lowercase pattern.
type Groups = HashMap<String, Group>;

/// The remote branches whose commits the move rewrote, as the changes a
/// force push makes: the remote-tracking ref stays put locally, since
/// `migrate import --everything` only rewrites local refs, and pushing
/// from it lets Git LFS's pre-push hook upload the files.
fn remote_updates(
    before: &BTreeMap<String, crate::Oid>,
    map: &HashMap<String, String>,
) -> Vec<RefChange> {
    before
        .iter()
        .filter(|(name, _)| name.starts_with("refs/remotes/") && !name.ends_with("/HEAD"))
        .filter_map(|(name, old)| {
            let new = map.get(old.as_str())?;
            (new != old.as_str()).then(|| RefChange {
                name: name.clone(),
                old: Some(old.clone()),
                new: Some(crate::Oid::new(new)),
            })
        })
        .collect()
}

/// Reads `--object-map` output: `old,new` per line.
fn read_object_map(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| line.split_once(','))
        .map(|(old, new)| (old.trim().to_owned(), new.trim().to_owned()))
        .collect()
}

/// Whether `.gitattributes` text holds only lines `migrate import` writes,
/// so taking it away loses nothing of the user's.
fn only_lfs_lines(text: &str) -> bool {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .all(|line| line.ends_with("filter=lfs diff=lfs merge=lfs -text"))
}

impl Repository {
    /// Every blob version of at least [`SMALLEST`] on local branches and
    /// tags, which are what a move rewrites, grouped by extension pattern
    /// ignoring case.
    fn history_blobs_by_pattern(
        &self,
        revs: &[&str],
        cancel: Option<&CancelToken>,
    ) -> Result<Groups> {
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
        let mut args = vec!["rev-list", "--objects", "--missing=allow-any"];
        args.extend_from_slice(revs);
        let objects = git.run(&command(&args))?.stdout;
        let sized = git.run(
            &command(&[
                "cat-file",
                "--batch-check=%(objectname) %(objecttype) %(objectsize) %(rest)",
            ])
            .stdin(objects),
        )?;
        let mut groups = Groups::new();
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
            let key = pattern.to_lowercase();
            let group = groups.entry(key.clone()).or_default();
            group.spellings.insert(pattern);
            if seen.insert(format!("{key} {oid}")) {
                group.blobs.push((oid.to_owned(), size));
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
        let detached = self.head_detached();
        if blockers.contains(&PurgeBlocker::NoCommits) {
            return Ok(LfsHistoryScan {
                blockers,
                lfs_installed,
                detached,
                ..LfsHistoryScan::default()
            });
        }
        let tracked: HashSet<String> = self
            .lfs_tracked()
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.to_lowercase())
            .collect();
        let groups = self.history_blobs_by_pattern(EVERYTHING, cancel)?;
        let mut candidates: Vec<LfsCandidate> = groups
            .into_iter()
            .map(|(pattern, group)| LfsCandidate {
                versions: group.blobs.len(),
                bytes: group.blobs.iter().map(|(_, size)| size).sum(),
                largest: group.blobs.iter().map(|(_, size)| *size).max().unwrap_or(0),
                tracked: tracked.contains(&pattern),
                pattern,
            })
            // Source code adds up too, but loses diffs and merges in LFS.
            .filter(|c| c.bytes >= SUGGEST_FROM && c.largest >= LARGE_FILE)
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
            detached,
        })
    }

    /// Whether HEAD is detached, which a move would leave on the old
    /// history.
    fn head_detached(&self) -> bool {
        self.detached_head().ok().flatten().is_some()
    }

    /// Adds Git LFS's hooks, which upload its files on push. Refuses in
    /// plain words when the repository has its own hook there.
    fn install_lfs_hooks(&self) -> Result<()> {
        let output = self.git().run_unchecked(
            &self
                .git()
                .command(["lfs", "install", "--local"])
                .cwd(self.root()),
        )?;
        if output.status.success() {
            return Ok(());
        }
        let text = format!(
            "{}{}",
            output.stdout_lossy(),
            String::from_utf8_lossy(&output.stderr)
        );
        if let Some(rest) = text.split("Hook already exists:").nth(1) {
            let hook = rest.split_whitespace().next().unwrap_or("pre-push");
            // A hook that already calls Git LFS is enough; set up only the
            // filters.
            let path = self.git_out(["rev-parse", "--git-path", &format!("hooks/{hook}")])?;
            let path = String::from_utf8_lossy(&path).trim().to_owned();
            let path = if Path::new(&path).is_absolute() {
                PathBuf::from(path)
            } else {
                self.root().join(path)
            };
            if std::fs::read_to_string(&path)
                .is_ok_and(|text| text.contains(&format!("git lfs {hook}")))
            {
                self.lfs_git(["lfs", "install", "--local", "--skip-repo"])?;
                return Ok(());
            }
            return Err(Error::Refused(format!(
                "This repository already has a {hook} hook, so Git LFS can't add its own, which uploads LFS files when you push. Add the line git lfs {hook} \"$@\" to that hook, then try again."
            )));
        }
        Err(Error::Refused(format!(
            "Git LFS couldn't set up this repository: {}",
            text.trim()
        )))
    }

    /// Rewrites every local branch and tag so files matching `patterns`
    /// (each `*.ext`, any case) are stored with Git LFS, after writing a
    /// safety backup to `backup_dir`. `.gitattributes` in every commit
    /// gets the patterns, and notes move to the rewritten commits.
    /// Remote-tracking refs and stashes keep the old history; the report
    /// lists the remote branches to force push. It never pushes.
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
        if self.head_detached() {
            return Err(refused(LFS_DETACHED.to_owned()));
        }
        let groups = self.history_blobs_by_pattern(EVERYTHING, None)?;
        let wanted: BTreeSet<String> = patterns.iter().map(|p| p.to_lowercase()).collect();
        let chosen: Vec<&Group> = wanted.iter().filter_map(|p| groups.get(p)).collect();
        let moving: Vec<&(String, u64)> = chosen.iter().flat_map(|g| &g.blobs).collect();
        if moving.is_empty() {
            return Err(refused(
                "No file of 1 KB or more on a branch or tag matches.".to_owned(),
            ));
        }
        // Every spelling seen, since the match is case-sensitive.
        let include: BTreeSet<&String> = chosen.iter().flat_map(|g| &g.spellings).collect();
        if self.untracked_attributes() {
            return Err(refused(
                ".gitattributes isn't committed, and the move would replace it. Commit it first."
                    .to_owned(),
            ));
        }
        self.install_lfs_hooks()
            .map_err(|error| refused(error.to_string()))?;

        progress(LfsMigrateStep::Backup);
        let backup = self.write_backup(backup_dir, &[])?;
        let failed = |error: Error| Error::Purge {
            message: error.to_string(),
            backup: Some(backup.clone()),
        };

        progress(LfsMigrateStep::Rewrite);
        let refs_before: BTreeMap<String, crate::Oid> = self.refs().map_err(failed)?;
        let map_file = backup.with_extension("object-map");
        let include = format!(
            "--include={}",
            include
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(",")
        );
        let object_map = format!("--object-map={}", map_file.display());
        // --yes: untracked files are safe, and changes to tracked ones
        // are a blocker. --skip-fetch: no network.
        self.lfs_git([
            "lfs",
            "migrate",
            "import",
            "--everything",
            "--yes",
            "--skip-fetch",
            include.as_str(),
            object_map.as_str(),
        ])
        .map_err(|error| {
            let _ = std::fs::remove_file(&map_file);
            failed(error)
        })?;
        let map = std::fs::read_to_string(&map_file);
        let _ = std::fs::remove_file(&map_file);
        let map = match map {
            Ok(text) => read_object_map(&text),
            Err(_)
                if !refs_before
                    .keys()
                    .any(|r| r.starts_with("refs/remotes/") || r.starts_with("refs/notes/")) =>
            {
                HashMap::new()
            }
            Err(error) => {
                return Err(failed(Error::Refused(format!(
                    "Git LFS didn't say which commits it rewrote, so Bonsai can't tell which remote branches to push or move notes to their commits: {error}"
                ))));
            }
        };
        // When this fails, the rest still finishes, and says so at the end.
        let notes = self.carry_notes(
            map.iter().map(|(old, new)| (old.as_str(), new.as_str())),
            None,
        );
        let updates = remote_updates(&refs_before, &map);
        // Nothing else points at the rewritten remote commits until
        // they're pushed; keep them from a prune.
        for update in &updates {
            if let (Some(rest), Some(new)) =
                (update.name.strip_prefix("refs/remotes/"), &update.new)
            {
                self.git_out(["update-ref", &format!("{PUSH_REFS}{rest}"), new.as_str()])
                    .map_err(failed)?;
            }
        }
        if self.work_dir().is_some() {
            // `migrate import` leaves pointer files in the working tree
            // (git-lfs 3.4); put the real contents back.
            self.lfs_git(["lfs", "checkout"]).map_err(failed)?;
        }

        progress(LfsMigrateStep::Verify);
        let mut revs = vec!["--branches", "--tags"];
        revs.extend(
            updates
                .iter()
                .filter_map(|u| u.new.as_ref())
                .map(crate::Oid::as_str),
        );
        let after = self.history_blobs_by_pattern(&revs, None).map_err(failed)?;
        let left: usize = wanted
            .iter()
            .filter_map(|p| after.get(p))
            .map(|g| g.blobs.len())
            .sum();
        if left > 0 {
            return Err(failed(Error::Refused(format!(
                "{left} matching file versions are still in history after the move."
            ))));
        }
        // Snapshots of uncommitted work hold the old copies too.
        self.forget_local_history(&[]).map_err(failed)?;
        notes.map_err(failed)?;
        let refs_after = self.refs().map_err(failed)?;
        Ok(LfsMigrateReport {
            backup,
            patterns: wanted.into_iter().collect(),
            versions: moving.len(),
            bytes: moving.iter().map(|(_, size)| size).sum(),
            refs: ref_changes(&refs_before, &refs_after),
            remote_updates: updates,
        })
    }

    /// Whether Git runs `args` without an error.
    fn git_ok<const N: usize>(&self, args: [&str; N]) -> bool {
        self.git()
            .run_unchecked(&self.git().command(args).cwd(self.root()))
            .is_ok_and(|output| output.status.success())
    }

    /// Whether the work tree has a `.gitattributes` Git doesn't track.
    fn untracked_attributes(&self) -> bool {
        self.work_dir()
            .is_some_and(|dir| dir.join(".gitattributes").exists())
            && !self.git_ok(["ls-files", "--error-unmatch", "--", ".gitattributes"])
    }

    /// Forgets the rewritten commits kept for a push to `remote`, or to
    /// every remote, once pushed or restored.
    ///
    /// # Errors
    /// When Git can't list or delete the refs.
    pub fn drop_lfs_push_refs(&self, remote: Option<&str>) -> Result<()> {
        let prefix = match remote {
            Some(remote) => format!("{PUSH_REFS}{remote}/"),
            None => PUSH_REFS.to_owned(),
        };
        let names = self.git_out(["for-each-ref", "--format=%(refname)", &prefix])?;
        for name in String::from_utf8_lossy(&names)
            .lines()
            .filter(|l| !l.is_empty())
        {
            self.git_out(["update-ref", "-d", name])?;
        }
        Ok(())
    }

    /// Restores a move's backup, and takes back the `.gitattributes`
    /// lines the move added to the work tree, so it's clean again.
    ///
    /// # Errors
    /// When the backup can't be read or Git fails.
    pub fn restore_lfs_backup(&self, bundle: &Path) -> Result<Vec<RefChange>> {
        // Only a .gitattributes as committed is the move's to take back.
        let as_committed = self.work_dir().is_some()
            && self.git_ok(["ls-files", "--error-unmatch", "--", ".gitattributes"])
            && self.git_ok(["diff", "--quiet", "HEAD", "--", ".gitattributes"]);
        let changes = self.restore_backup(bundle)?;
        self.drop_lfs_push_refs(None)?;
        let Some(work_dir) = self.work_dir().filter(|_| as_committed) else {
            return Ok(changes);
        };
        let attributes = work_dir.join(".gitattributes");
        let in_head = self
            .git()
            .run_unchecked(
                &self
                    .git()
                    .command(["cat-file", "-e", "HEAD:.gitattributes"])
                    .cwd(self.root()),
            )
            .is_ok_and(|output| output.status.success());
        if in_head {
            self.git_out(["checkout", "HEAD", "--", ".gitattributes"])?;
        } else if std::fs::read_to_string(&attributes).is_ok_and(|text| only_lfs_lines(&text)) {
            std::fs::remove_file(&attributes).map_err(|e| Error::Io {
                path: attributes.clone(),
                source: e,
            })?;
        }
        // Files the LFS filter made look changed now match again.
        let _ = self.git_out(["update-index", "-q", "--refresh"]);
        Ok(changes)
    }
}

/// The revisions a move rewrites: `--everything` rewrites what remote
/// branches reach too, though it only moves local refs.
const EVERYTHING: &[&str] = &["--branches", "--tags", "--remotes"];

/// Where rewritten remote commits wait for their push.
const PUSH_REFS: &str = "refs/bonsai/lfs-push/";

/// Why a detached HEAD stops a move.
pub const LFS_DETACHED: &str =
    "HEAD isn't on a branch, so it would stay on the old history. Switch to a branch first.";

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

    #[test]
    fn maps_remote_branches_to_rewritten_commits() {
        let map = read_object_map("aaa,bbb\nccc,ccc\n");
        let before: BTreeMap<String, crate::Oid> = [
            ("refs/heads/main", "aaa"),
            ("refs/remotes/origin/main", "aaa"),
            ("refs/remotes/origin/HEAD", "aaa"),
            ("refs/remotes/origin/docs", "ccc"),
            ("refs/remotes/origin/other", "ddd"),
        ]
        .into_iter()
        .map(|(name, oid)| (name.to_owned(), crate::Oid::new(oid)))
        .collect();
        let updates = remote_updates(&before, &map);
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].name, "refs/remotes/origin/main");
        assert_eq!(updates[0].new.as_ref().unwrap().as_str(), "bbb");
    }

    #[test]
    fn tells_lfs_lines_from_the_users() {
        assert!(only_lfs_lines(
            "*.psd filter=lfs diff=lfs merge=lfs -text\n\n"
        ));
        assert!(!only_lfs_lines(
            "*.psd filter=lfs diff=lfs merge=lfs -text\n*.sh text eol=lf\n"
        ));
    }
}

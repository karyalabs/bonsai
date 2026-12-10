//! A submodule both sides of a merge moved to different commits: which
//! commits they are, the submodule's commits that have both, and settling
//! the conflict on one of them.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::{Error, Oid, Repository, Result};

/// How many commits that have both sides [`Repository::submodule_conflict`]
/// lists at most.
const CONTAINING_SHOWN: usize = 5;

/// A submodule in conflict: each side recorded another commit for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmoduleConflict {
    pub path: PathBuf,
    /// Where both sides started from, if it had the submodule.
    pub base: Option<Oid>,
    /// The current side's commit, or `None` when that side deleted it.
    pub ours: Option<PinnedCommit>,
    /// The incoming side's commit, or `None` when that side deleted it.
    pub theirs: Option<PinnedCommit>,
    /// The submodule's commits that have both sides' commits, earliest
    /// first; one side's own commit when it already has the other's.
    pub containing: Vec<PinnedCommit>,
    /// The commit checked out in the submodule, when it's neither side's.
    pub checked_out: Option<PinnedCommit>,
    /// Whether the submodule is cloned here, so its commits can be read.
    pub cloned: bool,
}

/// A commit of the submodule, with its summary when the submodule has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedCommit {
    pub oid: Oid,
    pub summary: Option<String>,
    /// Whether the submodule's clone has the commit: not before a fetch
    /// brings it, nor when the submodule isn't cloned.
    pub present: bool,
}

impl Repository {
    /// The conflict at `path` when it's a submodule both sides moved, as
    /// a merge, rebase or cherry-pick leaves it: `None` for any other
    /// path, such as a file in conflict.
    ///
    /// # Errors
    /// When Git can't read the index.
    pub fn submodule_conflict(&self, path: &Path) -> Result<Option<SubmoduleConflict>> {
        let stages = self.conflict_stages(path)?;
        // Each side that has the path has a submodule there; a side that
        // made it a file is a conflict about the file instead.
        let sides: Vec<&(String, String, u8)> =
            stages.iter().filter(|(_, _, stage)| *stage >= 2).collect();
        if sides.is_empty() || sides.iter().any(|(mode, _, _)| mode != "160000") {
            return Ok(None);
        }
        let at = |want: u8| {
            stages
                .iter()
                .find(|(mode, _, stage)| *stage == want && mode == "160000")
                .map(|(_, oid, _)| Oid::new(oid))
        };
        let dir = self.root().join(path);
        let cloned = dir.join(".git").exists();
        let sub = |args: &[&str]| -> Option<String> {
            if !cloned {
                return None;
            }
            let output = self
                .git()
                .run_unchecked(&self.git().command(args).cwd(&dir))
                .ok()?;
            output
                .status
                .success()
                .then(|| output.stdout_lossy().trim().to_owned())
        };
        let pinned = |oid: Oid| {
            let summary = sub(&[
                "log",
                "-1",
                "--no-show-signature",
                "--format=%s",
                &format!("{}^{{commit}}", oid.as_str()),
                "--",
            ]);
            PinnedCommit {
                present: summary.is_some(),
                summary: summary.filter(|s| !s.is_empty()),
                oid,
            }
        };
        let (ours, theirs) = (at(2), at(3));
        let mut containing = Vec::new();
        if let (Some(ours), Some(theirs)) = (&ours, &theirs) {
            let has = |a: &Oid, b: &Oid| {
                sub(&["merge-base", "--is-ancestor", a.as_str(), b.as_str()]).is_some()
            };
            if has(ours, theirs) {
                containing.push(theirs.clone());
            } else if has(theirs, ours) {
                containing.push(ours.clone());
            } else if let Some(found) = sub(&[
                "rev-list",
                "--parents",
                "--ancestry-path",
                "--topo-order",
                "--reverse",
                "--all",
                &format!("^{}", ours.as_str()),
            ]) {
                // The earliest commits that descend from both: each one
                // after theirs too, and none of their own parents is.
                let after_theirs = sub(&[
                    "rev-list",
                    "--ancestry-path",
                    "--all",
                    &format!("^{}", theirs.as_str()),
                ])
                .unwrap_or_default();
                let after_theirs: std::collections::HashSet<&str> = after_theirs.lines().collect();
                // Each line is a commit, then its parents.
                let both: Vec<Vec<&str>> = found
                    .lines()
                    .map(|line| line.split(' ').collect::<Vec<_>>())
                    .filter(|line| line.first().is_some_and(|oid| after_theirs.contains(oid)))
                    .collect();
                let set: std::collections::HashSet<&str> =
                    both.iter().map(|line| line[0]).collect();
                containing.extend(
                    both.iter()
                        .filter(|line| !line[1..].iter().any(|parent| set.contains(parent)))
                        .take(CONTAINING_SHOWN)
                        .map(|line| Oid::new(line[0])),
                );
            }
        }
        let head = sub(&["rev-parse", "--verify", "-q", "HEAD"]).map(Oid::new);
        let checked_out = head.filter(|head| {
            ours.as_ref() != Some(head)
                && theirs.as_ref() != Some(head)
                && !containing.contains(head)
        });
        Ok(Some(SubmoduleConflict {
            path: path.to_owned(),
            base: at(1),
            ours: ours.map(&pinned),
            theirs: theirs.map(&pinned),
            containing: containing.into_iter().map(&pinned).collect(),
            checked_out: checked_out.map(&pinned),
            cloned,
        }))
    }

    /// Settles a submodule's conflict at `path` on `commit`, and checks it
    /// out in the submodule when that can be done without losing anything
    /// there. `false` when the checkout was left as it was, such as for
    /// a submodule with changes of its own or one that isn't cloned.
    ///
    /// # Errors
    /// When Git can't record the commit.
    pub fn resolve_submodule(&self, path: &Path, commit: &Oid) -> Result<bool> {
        if !commit.as_str().chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::Refused(format!("{commit} isn't a commit.")));
        }
        let mut cacheinfo = OsString::from("160000,");
        cacheinfo.push(commit.as_str());
        cacheinfo.push(",");
        cacheinfo.push(path.as_os_str());
        self.git().run(
            &self
                .git()
                .command([
                    OsString::from("update-index"),
                    "--cacheinfo".into(),
                    cacheinfo,
                ])
                .cwd(self.root()),
        )?;
        let dir = self.root().join(path);
        if !dir.join(".git").exists() {
            return Ok(false);
        }
        // Only a submodule with nothing of its own changed moves: its
        // checkout is someone's work too. Untracked files, such as build
        // output, are fine: checkout refuses to overwrite them.
        if !self.submodule_clean(&dir, false) {
            return Ok(false);
        }
        let moved = self.git().run_unchecked(
            &self
                .git()
                .command(["checkout", "-q", "--detach", commit.as_str()])
                .cwd(&dir),
        )?;
        Ok(moved.status.success())
    }

    /// Whether the submodule checked out at `dir` has no changes of its
    /// own, counting untracked files when `untracked`.
    fn submodule_clean(&self, dir: &Path, untracked: bool) -> bool {
        let untracked = if untracked {
            "--untracked-files=all"
        } else {
            "--untracked-files=no"
        };
        self.git()
            .run_unchecked(
                &self
                    .git()
                    .command([
                        "status",
                        "--porcelain",
                        "--ignore-submodules=none",
                        untracked,
                    ])
                    .cwd(dir),
            )
            .is_ok_and(|out| out.status.success() && out.stdout.is_empty())
    }

    /// Settles a submodule's conflict at `path` by removing it, as the side
    /// that deleted it did. Its folder goes too when nothing there would
    /// be lost: its history stays in the repository's own Git folder.
    /// `false` when the folder was left.
    ///
    /// # Errors
    /// When Git can't remove it from the index.
    pub fn remove_conflicted_submodule(&self, path: &Path) -> Result<bool> {
        self.git().run(
            &self
                .git()
                .command([
                    OsString::from("update-index"),
                    "--force-remove".into(),
                    "--".into(),
                    path.as_os_str().to_owned(),
                ])
                .cwd(self.root()),
        )?;
        let dir = self.root().join(path);
        if !dir.exists() {
            return Ok(true);
        }
        // An absorbed submodule's folder only holds a `.git` file pointing
        // into the repository's own Git folder; one with its history inside
        // stays, as does one with changes.
        let absorbed = dir.join(".git").is_file();
        if !absorbed || !self.submodule_clean(&dir, true) {
            return Ok(false);
        }
        Ok(std::fs::remove_dir_all(&dir).is_ok())
    }

    /// The index entries at `path` while it's in conflict: mode, object
    /// and stage of each.
    fn conflict_stages(&self, path: &Path) -> Result<Vec<(String, String, u8)>> {
        let listed = self.git().run(
            &self
                .git()
                .command([
                    OsString::from("--literal-pathspecs"),
                    "ls-files".into(),
                    "-z".into(),
                    "--stage".into(),
                    "--".into(),
                    path.as_os_str().to_owned(),
                ])
                .cwd(self.root()),
        )?;
        Ok(listed
            .stdout
            .split(|&b| b == 0)
            .filter_map(|record| {
                let tab = record.iter().position(|&b| b == b'\t')?;
                if crate::path::path_from_bytes(&record[tab + 1..]) != path {
                    return None;
                }
                let meta = std::str::from_utf8(&record[..tab]).ok()?;
                let mut fields = meta.split(' ');
                let mode = fields.next()?.to_owned();
                let oid = fields.next()?.to_owned();
                let stage = fields.next()?.parse().ok()?;
                Some((mode, oid, stage))
            })
            .collect())
    }

    /// The commit side `stage` (2 for ours, 3 for theirs) recorded for a
    /// submodule in conflict at `path`, if it's one.
    pub(crate) fn submodule_side(&self, path: &Path, stage: u8) -> Result<Option<Oid>> {
        Ok(self
            .conflict_stages(path)?
            .into_iter()
            .find(|(mode, _, s)| *s == stage && mode == "160000")
            .map(|(_, oid, _)| Oid::new(oid)))
    }
}

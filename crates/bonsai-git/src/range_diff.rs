//! Branch versions: what a rebase, amend or force-push changed in a
//! branch's commits, read with `git range-diff` (CONTEXT.md: Branch
//! version).

use crate::{Error, Oid, Repository, Result};

/// How a commit in one version matches the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionChange {
    /// The same change in both versions (its id may differ after a rebase).
    Same,
    /// In both versions, with a different change or message.
    Changed,
    /// Only in the new version.
    Added,
    /// Only in the old version.
    Dropped,
}

/// One commit's pairing between two versions of a branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionCommit {
    pub change: VersionChange,
    /// The commit's abbreviated id in the old version.
    pub old: Option<String>,
    /// The commit's abbreviated id in the new version.
    pub new: Option<String>,
    pub summary: String,
    /// For a changed commit, how its patch changed: a diff of the two
    /// diffs, as `git range-diff` prints it.
    pub interdiff: String,
}

/// An earlier version of a branch to compare it with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchVersion {
    pub oid: Oid,
    /// Where it came from, such as `Before the rebase` or `origin/feature`.
    pub label: String,
    /// When the branch moved away from it, in seconds since the epoch;
    /// `None` for the upstream branch.
    pub time: Option<i64>,
}

/// Parses `git range-diff --no-color` output.
#[must_use]
pub fn parse_range_diff(text: &str) -> Vec<VersionCommit> {
    let mut commits: Vec<VersionCommit> = Vec::new();
    for line in text.lines() {
        if let Some(commit) = header(line) {
            commits.push(commit);
        } else if let Some(last) = commits.last_mut()
            && last.change == VersionChange::Changed
        {
            let line = line.strip_prefix("    ").unwrap_or(line);
            last.interdiff.push_str(line);
            last.interdiff.push('\n');
        }
    }
    for commit in &mut commits {
        let trimmed = commit.interdiff.trim_end().len();
        commit.interdiff.truncate(trimmed);
    }
    commits
}

/// A pairing line: `1:  abc1234 ! 1:  def5678 Summary`.
fn header(line: &str) -> Option<VersionCommit> {
    let rest = line.trim_start();
    let (old_number, rest) = rest.split_once(':')?;
    if !(old_number == "-" || old_number.chars().all(|c| c.is_ascii_digit())) {
        return None;
    }
    let rest = rest.trim_start();
    let (old, rest) = rest.split_once(' ')?;
    let (marker, rest) = rest.split_once(' ')?;
    let change = match marker {
        "=" => VersionChange::Same,
        "!" => VersionChange::Changed,
        ">" => VersionChange::Added,
        "<" => VersionChange::Dropped,
        _ => return None,
    };
    let rest = rest.trim_start();
    let (new_number, rest) = rest.split_once(':')?;
    if !(new_number == "-" || new_number.chars().all(|c| c.is_ascii_digit())) {
        return None;
    }
    let rest = rest.trim_start();
    let (new, summary) = rest.split_once(' ').unwrap_or((rest, ""));
    let id = |id: &str| (!id.starts_with('-')).then(|| id.to_owned());
    Some(VersionCommit {
        change,
        old: id(old),
        new: id(new),
        summary: summary.to_owned(),
        interdiff: String::new(),
    })
}

/// How readily `range-diff` pairs a commit with a rewritten one. Git's
/// default of 60% treats an amended one-line commit as dropped and added.
const CREATION_FACTOR: &str = "--creation-factor=95";

/// How many reflog entries to look through for earlier versions.
const REFLOG_DEPTH: &str = "-n50";
const REFLOG_ENTRIES: usize = 50;

impl Repository {
    /// Earlier versions of `branch`, newest first: its upstream when the
    /// two have diverged, then each tip a rebase, amend or reset moved
    /// away from without keeping it.
    ///
    /// # Errors
    /// When Git can't read the branch.
    pub fn branch_versions(
        &self,
        branch: &str,
        upstream: Option<&str>,
    ) -> Result<Vec<BranchVersion>> {
        let tip = self.resolve_commit(&format!("refs/heads/{branch}"))?;
        let mut versions: Vec<BranchVersion> = Vec::new();
        if let Some(upstream) = upstream
            && let Some(theirs) = self.resolve_commit(upstream).ok()
            && theirs != tip
            && !self.contains(&tip, &theirs)?
            && !self.contains(&theirs, &tip)?
        {
            versions.push(BranchVersion {
                oid: theirs,
                label: upstream.to_owned(),
                time: None,
            });
        }
        let output = self.git().run_unchecked(
            &self
                .git()
                .command([
                    "log",
                    "-g",
                    REFLOG_DEPTH,
                    "--date=unix",
                    "--format=%H%x1f%gd%x1f%gs",
                    &format!("refs/heads/{branch}"),
                    "--",
                ])
                .cwd(self.root()),
        )?;
        if !output.status.success() {
            return Ok(versions);
        }
        let text = output.stdout_lossy();
        let entries: Vec<(Oid, i64, &str)> = text
            .lines()
            .filter_map(|line| {
                let mut fields = line.splitn(3, '\u{1f}');
                let oid = Oid::new(fields.next()?);
                let time = fields
                    .next()?
                    .rsplit_once("@{")
                    .and_then(|(_, t)| t.trim_end_matches('}').parse().ok())
                    .unwrap_or(0);
                Some((oid, time, fields.next().unwrap_or_default()))
            })
            .collect();
        // Each entry moved the branch from the next (older) entry's tip.
        for pair in entries.windows(2) {
            let [(new, time, message), (old, ..)] = pair else {
                continue;
            };
            if old == new || versions.iter().any(|v| &v.oid == old) || self.contains(new, old)? {
                continue;
            }
            versions.push(BranchVersion {
                oid: old.clone(),
                label: before(message),
                time: Some(*time),
            });
        }
        Ok(versions)
    }

    /// Earlier versions of a remote branch such as `origin/feature`,
    /// newest first: where it was when you last looked (see
    /// [`Self::mark_looked`]), then where each fetch or push moved it from.
    /// Versions Git has cleaned up, or that share no history with the
    /// branch now, are left out.
    ///
    /// # Errors
    /// When the remote branch doesn't exist.
    pub fn remote_branch_versions(&self, remote_branch: &str) -> Result<RemoteVersions> {
        let full = format!("refs/remotes/{remote_branch}");
        let tip = self.resolve_commit(&full).map_err(|_| {
            Error::Refused(format!(
                "{remote_branch} no longer exists. Fetch, or choose another branch."
            ))
        })?;
        let looked = self.last_looked(remote_branch);
        let nothing_new = looked.as_ref().is_some_and(|(oid, _)| *oid == tip);
        let looked_before = looked.is_some();
        let mut versions: Vec<BranchVersion> = Vec::new();
        let related = |old: &Oid| {
            self.merge_base(old.as_str(), tip.as_str())
                .ok()
                .flatten()
                .is_some()
        };
        if let Some((oid, time)) = looked
            && oid != tip
            && related(&oid)
        {
            versions.push(BranchVersion {
                oid,
                label: "When you last looked".to_owned(),
                time: Some(time),
            });
        }
        for (old, time, message) in self.ref_moves(&full)? {
            if old == tip || versions.iter().any(|v| v.oid == old) || !related(&old) {
                continue;
            }
            let label = if message.starts_with("update by push") {
                "Before your push".to_owned()
            } else if message.starts_with("fetch") || message.starts_with("pull") {
                "Before the fetch".to_owned()
            } else {
                before(&message)
            };
            versions.push(BranchVersion {
                oid: old,
                label,
                time: Some(time),
            });
        }
        Ok(RemoteVersions {
            tip,
            versions,
            nothing_new,
            looked_before,
        })
    }

    /// Remembers `tip` as the version of a remote branch such as
    /// `origin/feature` you last looked at, and forgets remote branches
    /// that no longer exist.
    ///
    /// # Errors
    /// When the note can't be written.
    pub fn mark_looked(&self, remote_branch: &str, tip: &Oid) -> Result<()> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let path = self.common_dir().join(LOOKED);
        let io = |source| Error::Io {
            path: path.clone(),
            source,
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(io)?;
        }
        // Read before locking, so the lock is held only for the write.
        let existing = self.remote_branch_names();
        // Other windows and worktrees share the note: one writer at a time.
        let lock = path.with_extension("lock");
        let mut tries = 0;
        let _held = loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock)
            {
                Ok(_) => break RemoveOnDrop(lock.clone()),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && tries < 50 => {
                    tries += 1;
                    // One left by a crash: writers hold it for milliseconds.
                    let stale = std::fs::metadata(&lock)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age > std::time::Duration::from_secs(10));
                    // Only the one waiter whose rename wins removes it.
                    let claimed = lock.with_extension(format!("lock.{}", std::process::id()));
                    if stale && std::fs::rename(&lock, &claimed).is_ok() {
                        let _ = std::fs::remove_file(&claimed);
                        continue;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(error) => return Err(io(error)),
            }
        };
        let mut lines: Vec<String> = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .filter(|line| {
                looked_line(line).is_some_and(|(_, _, name)| {
                    name != remote_branch && existing.as_ref().is_none_or(|e| e.contains(name))
                })
            })
            .map(str::to_owned)
            .collect();
        lines.push(format!("{} {now} {remote_branch}", tip.as_str()));
        let temporary = path.with_extension("new");
        std::fs::write(&temporary, lines.join("\n") + "\n").map_err(io)?;
        std::fs::rename(&temporary, &path).map_err(io)
    }

    /// Every remote branch, such as `origin/feature`; `None` when Git
    /// can't say (then nothing is forgotten).
    fn remote_branch_names(&self) -> Option<std::collections::HashSet<String>> {
        let output = self
            .git()
            .run(
                &self
                    .git()
                    .command([
                        "for-each-ref",
                        "--format=%(refname:strip=2)",
                        "refs/remotes",
                    ])
                    .cwd(self.root()),
            )
            .ok()?;
        Some(output.stdout_lossy().lines().map(str::to_owned).collect())
    }

    /// Where a remote branch was when you last looked, and when.
    #[must_use]
    pub fn last_looked(&self, remote_branch: &str) -> Option<(Oid, i64)> {
        let text = std::fs::read_to_string(self.common_dir().join(LOOKED)).ok()?;
        text.lines()
            .filter_map(looked_line)
            .find(|(_, _, name)| *name == remote_branch)
            .map(|(oid, time, _)| (Oid::new(oid), time))
    }

    /// Each tip `full_ref`'s reflog says it moved away from, with when
    /// and the reflog message, newest first.
    fn ref_moves(&self, full_ref: &str) -> Result<Vec<(Oid, i64, String)>> {
        // The reflog file has each entry's old tip too, so the first fetch
        // after a clone (which writes no entry) still counts.
        if let Ok(text) = std::fs::read_to_string(self.common_dir().join("logs").join(full_ref)) {
            let mut moves: Vec<(Oid, i64, String)> = text
                .lines()
                .filter_map(|line| {
                    let (head, message) = line.split_once('\t').unwrap_or((line, ""));
                    let mut words = head.split(' ');
                    let old = words.next()?;
                    let new = words.next()?;
                    // `<name> <email> <time> <zone>`: the time is second last.
                    let mut tail = head.rsplit(' ');
                    tail.next();
                    let time = tail.next()?.parse().ok()?;
                    (old != new && old.bytes().any(|b| b != b'0'))
                        .then(|| (Oid::new(old), time, message.to_owned()))
                })
                .collect();
            moves.reverse();
            moves.truncate(REFLOG_ENTRIES);
            return Ok(moves);
        }
        let output = self.git().run_unchecked(
            &self
                .git()
                .command([
                    "log",
                    "-g",
                    REFLOG_DEPTH,
                    "--date=unix",
                    "--format=%H%x1f%gd%x1f%gs",
                    full_ref,
                    "--",
                ])
                .cwd(self.root()),
        )?;
        if !output.status.success() {
            return Ok(Vec::new());
        }
        let text = output.stdout_lossy();
        let entries: Vec<(Oid, i64, &str)> = text
            .lines()
            .filter_map(|line| {
                let mut fields = line.splitn(3, '\u{1f}');
                let oid = Oid::new(fields.next()?);
                let time = fields
                    .next()?
                    .rsplit_once("@{")
                    .and_then(|(_, t)| t.trim_end_matches('}').parse().ok())
                    .unwrap_or(0);
                Some((oid, time, fields.next().unwrap_or_default()))
            })
            .collect();
        // Each entry moved the ref from the next (older) entry's tip.
        Ok(entries
            .windows(2)
            .filter_map(|pair| {
                let [(new, time, message), (old, ..)] = pair else {
                    return None;
                };
                (old != new).then(|| (old.clone(), *time, (*message).to_owned()))
            })
            .collect())
    }

    /// How the commits of `new` differ from those of `old`, each version
    /// counted from where it left `onto` (such as `main`). Without `onto`,
    /// or when it is one of the two, both start where they split.
    ///
    /// # Errors
    /// When either version doesn't exist or `git range-diff` fails.
    pub fn compare_versions(
        &self,
        old: &str,
        new: &str,
        onto: Option<&str>,
    ) -> Result<Vec<VersionCommit>> {
        let shared = self.merge_base(old, new)?;
        let base = |tip: &str| -> Result<Option<String>> {
            match onto {
                Some(onto) if onto != old && onto != new => self.merge_base(onto, tip),
                _ => Ok(None),
            }
        };
        let old_base = base(old)?.or_else(|| shared.clone());
        let new_base = base(new)?.or_else(|| shared.clone());
        let range = |base: Option<String>, tip: &str| match base {
            Some(base) => format!("{base}..{tip}"),
            None => tip.to_owned(),
        };
        let output = self.git().run(
            &self
                .git()
                .command([
                    "range-diff",
                    "--no-color",
                    CREATION_FACTOR,
                    &range(old_base, old),
                    &range(new_base, new),
                ])
                .cwd(self.root()),
        )?;
        Ok(parse_range_diff(&output.stdout_lossy()))
    }

    /// The commit checked out now, read from Git.
    ///
    /// # Errors
    /// On a branch with no commits yet.
    pub fn head_commit(&self) -> Result<Oid> {
        self.resolve_commit("HEAD")
    }

    fn resolve_commit(&self, revision: &str) -> Result<Oid> {
        let output = self.git().run(
            &self
                .git()
                .command([
                    "rev-parse",
                    "--verify",
                    "-q",
                    &format!("{revision}^{{commit}}"),
                ])
                .cwd(self.root()),
        )?;
        Ok(Oid::new(output.stdout_lossy().trim()))
    }

    /// Whether `ancestor` is in `tip`'s history.
    fn contains(&self, tip: &Oid, ancestor: &Oid) -> Result<bool> {
        let output = self.git().run_unchecked(
            &self
                .git()
                .command([
                    "merge-base",
                    "--is-ancestor",
                    ancestor.as_str(),
                    tip.as_str(),
                ])
                .cwd(self.root()),
        )?;
        Ok(output.status.success())
    }

    fn merge_base(&self, a: &str, b: &str) -> Result<Option<String>> {
        let output = self
            .git()
            .run_unchecked(&self.git().command(["merge-base", a, b]).cwd(self.root()))?;
        let oid = output.stdout_lossy().trim().to_owned();
        Ok((output.status.success() && !oid.is_empty()).then_some(oid))
    }
}

/// Where Bonsai keeps the remote branch tips you last looked at, in the
/// Git folder (not as refs, which a mirror push would send).
const LOOKED: &str = "bonsai/last-looked";

/// A remote branch's earlier versions, from
/// [`Repository::remote_branch_versions`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteVersions {
    /// Where the branch is now: what the versions compare with.
    pub tip: Oid,
    pub versions: Vec<BranchVersion>,
    /// You last looked at it where it is now.
    pub nothing_new: bool,
    /// You've looked at it before.
    pub looked_before: bool,
}

/// Deletes a lock file when dropped.
struct RemoveOnDrop(std::path::PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// `<oid> <time> <remote branch>`.
fn looked_line(line: &str) -> Option<(&str, i64, &str)> {
    let (oid, rest) = line.split_once(' ')?;
    let (time, name) = rest.split_once(' ')?;
    Some((oid, time.parse().ok()?, name))
}

/// What a version was before, from the reflog message that moved the
/// branch away from it.
fn before(message: &str) -> String {
    let head = message.split(':').next().unwrap_or_default();
    let what = if head.starts_with("rebase") || head.starts_with("pull --rebase") {
        "the rebase"
    } else if head.contains("amend") {
        "amending"
    } else if head.starts_with("reset") {
        "the reset"
    } else if head.starts_with("pull") || head.starts_with("fetch") {
        "the pull"
    } else if head.starts_with("branch") {
        "the branch was moved"
    } else {
        return format!("Before: {message}");
    };
    format!("Before {what}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_range_diff_output() {
        let text = "-:  ------- > 1:  abfb7c2 base 3\n 1:  52a8fb2 = 2:  4705f3f Add x\n2:  9be2df5 < -:  ------- Add y\n4:  fb2d455 ! 4:  48df3b0 Grow: y\n    @@ y\n     +4\n    -+5\n    ++five\n\n     +6\n";
        let commits = parse_range_diff(text);
        let changes: Vec<VersionChange> = commits.iter().map(|c| c.change).collect();
        assert_eq!(
            changes,
            [
                VersionChange::Added,
                VersionChange::Same,
                VersionChange::Dropped,
                VersionChange::Changed
            ]
        );
        assert_eq!(commits[0].old, None);
        assert_eq!(commits[0].new.as_deref(), Some("abfb7c2"));
        assert_eq!(commits[2].new, None);
        assert_eq!(commits[3].summary, "Grow: y");
        assert_eq!(commits[3].interdiff, "@@ y\n +4\n-+5\n++five\n\n +6");
        assert_eq!(commits[1].interdiff, "");
    }

    #[test]
    fn names_the_versions_a_branch_moved_away_from() {
        assert_eq!(
            before("rebase (finish): refs/heads/f onto abc"),
            "Before the rebase"
        );
        assert_eq!(before("commit (amend): Fix"), "Before amending");
        assert_eq!(before("reset: moving to HEAD~1"), "Before the reset");
        assert_eq!(before("weird"), "Before: weird");
    }
}

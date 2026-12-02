//! Branch versions: what a rebase, amend or force-push changed in a
//! branch's commits, read with `git range-diff` (CONTEXT.md: Branch
//! version).

use crate::{Oid, Repository, Result};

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

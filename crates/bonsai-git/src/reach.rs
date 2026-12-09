//! Where a commit has got to: the first release that includes it and the
//! branches that contain it.

use crate::{Oid, Repository, Result};

/// The releases and branches that contain a commit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommitReach {
    /// The oldest tag that contains the commit.
    pub first_tag: Option<String>,
    /// Whether the repository has any tags, so a commit without
    /// `first_tag` is one that hasn't been released yet.
    pub has_tags: bool,
    /// Local branches that contain the commit.
    pub branches: Vec<String>,
    /// Remote-tracking branches that contain the commit, such as
    /// `origin/main`.
    pub remote_branches: Vec<String>,
    /// The merge that brought the commit into the main line, when it came
    /// in through one rather than being committed there.
    pub merged_in: Option<MergedIn>,
}

/// A merge commit on a branch's own line that brought a commit in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergedIn {
    pub merge: Oid,
    pub summary: String,
    /// The line's branch name, such as `main` (also for `origin/main`).
    pub branch: String,
}

/// How long a main line is followed back: past this many commits after
/// the one asked about, the merge is left unsaid.
const MERGE_SEARCH_LIMIT: usize = 20_000;

impl Repository {
    /// Reads which tags and branches contain `oid`.
    ///
    /// # Errors
    /// When Git can't read the repository's refs.
    pub fn commit_reach(&self, oid: &Oid) -> Result<CommitReach> {
        let git = self.git();
        let refs = git.run(
            &git.command([
                "for-each-ref",
                "--format=%(refname)",
                "--contains",
                oid.as_str(),
                "refs/heads",
                "refs/remotes",
            ])
            .cwd(self.root()),
        )?;
        let mut reach = CommitReach::default();
        for name in refs.stdout_lossy().lines() {
            if let Some(branch) = name.strip_prefix("refs/heads/") {
                reach.branches.push(branch.to_owned());
            } else if let Some(branch) = name.strip_prefix("refs/remotes/")
                && !branch.ends_with("/HEAD")
            {
                reach.remote_branches.push(branch.to_owned());
            }
        }
        let tags = git.run(
            &git.command([
                "for-each-ref",
                "--count=1",
                "--sort=creatordate",
                "--format=%(refname:strip=2)",
                "--contains",
                oid.as_str(),
                "refs/tags",
            ])
            .cwd(self.root()),
        )?;
        reach.first_tag = tags
            .stdout_lossy()
            .lines()
            .next()
            .map(str::to_owned)
            .filter(|tag| !tag.is_empty());
        reach.has_tags = reach.first_tag.is_some() || {
            let any = git.run(
                &git.command(["for-each-ref", "--count=1", "--format=x", "refs/tags"])
                    .cwd(self.root()),
            )?;
            !any.stdout_lossy().trim().is_empty()
        };
        reach.merged_in = self
            .main_line(&reach)
            .and_then(|branch| self.merged_in(oid, &branch));
        Ok(reach)
    }

    /// The branch that counts as the main line among those containing the
    /// commit, as a full ref: a remote's default branch, else a usual main
    /// branch name, locally or on a remote.
    fn main_line(&self, reach: &CommitReach) -> Option<String> {
        let git = self.git();
        let mut candidates = Vec::new();
        for remote in ["origin", "upstream"] {
            let head = format!("refs/remotes/{remote}/HEAD");
            if let Some(default) = git
                .run_unchecked(
                    &git.command(["symbolic-ref", "--quiet", head.as_str()])
                        .cwd(self.root()),
                )
                .ok()
                .filter(|o| o.status.success())
                .map(|o| o.stdout_lossy().trim().to_owned())
                .filter(|text| text.starts_with("refs/remotes/"))
            {
                candidates.push(default);
            }
        }
        for name in ["main", "master", "trunk", "develop"] {
            candidates.push(format!("refs/heads/{name}"));
            candidates.push(format!("refs/remotes/origin/{name}"));
            candidates.push(format!("refs/remotes/upstream/{name}"));
        }
        candidates.into_iter().find(|full| {
            if let Some(name) = full.strip_prefix("refs/heads/") {
                reach.branches.iter().any(|b| b == name)
            } else if let Some(name) = full.strip_prefix("refs/remotes/") {
                reach.remote_branches.iter().any(|b| b == name)
            } else {
                false
            }
        })
    }

    /// The merge on `line`'s first-parent chain that brought `oid` in: the
    /// oldest commit on that chain descended from `oid`. None when `oid`
    /// was committed on the line itself, or the history is too long.
    ///
    /// A merge whose first parent is the topic (as `git pull` makes) and
    /// that the line then fast-forwarded to is taken at its word, as Git's
    /// own first-parent view does.
    fn merged_in(&self, oid: &Oid, line: &str) -> Option<MergedIn> {
        let git = self.git();
        let range = format!("{}..{line}", oid.as_str());
        let list = |extra: &str| -> Option<Vec<String>> {
            let cap = format!("--max-count={}", MERGE_SEARCH_LIMIT + 1);
            let args = [
                "rev-list",
                extra,
                cap.as_str(),
                "--end-of-options",
                range.as_str(),
            ];
            let output = git.run(&git.command(args).cwd(self.root())).ok()?;
            let commits: Vec<String> = output.stdout_lossy().lines().map(str::to_owned).collect();
            (commits.len() <= MERGE_SEARCH_LIMIT).then_some(commits)
        };
        // Descendants of `oid`: every one is printed anyway, so no cap.
        let descendants: std::collections::HashSet<String> = git
            .run(
                &git.command([
                    "rev-list",
                    "--ancestry-path",
                    "--end-of-options",
                    range.as_str(),
                ])
                .cwd(self.root()),
            )
            .ok()?
            .stdout_lossy()
            .lines()
            .map(str::to_owned)
            .collect();
        // The first-parent chain is in chain order whatever the dates say,
        // newest first, so the last descendant on it is the oldest.
        let merge = list("--first-parent")?
            .into_iter()
            .rev()
            .find(|c| descendants.contains(c))?;
        let details = git
            .run(
                &git.command(["log", "-1", "--format=%P%x00%s", merge.as_str()])
                    .cwd(self.root()),
            )
            .ok()?
            .stdout_lossy();
        let (parents, summary) = details.trim_end_matches('\n').split_once('\0')?;
        let mut parents = parents.split_whitespace();
        let first_parent = parents.next()?;
        // A child with one parent means the commit sits on the line.
        parents.next()?;
        // Committed on the line itself, and this merge merely follows it.
        let on_line = git
            .run_unchecked(
                &git.command(["merge-base", "--is-ancestor", oid.as_str(), first_parent])
                    .cwd(self.root()),
            )
            .is_ok_and(|o| o.status.success());
        if on_line {
            return None;
        }
        let branch = line
            .strip_prefix("refs/heads/")
            .or_else(|| {
                line.strip_prefix("refs/remotes/")
                    .and_then(|r| r.split_once('/'))
                    .map(|(_, name)| name)
            })
            .unwrap_or(line);
        Some(MergedIn {
            merge: Oid::new(merge),
            summary: summary.to_owned(),
            branch: branch.to_owned(),
        })
    }
}

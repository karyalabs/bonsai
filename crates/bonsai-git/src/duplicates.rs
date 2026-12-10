//! Finding changes a branch has twice, which pulling after a rebase leaves
//! behind (each commit once as rebased, once as it was, joined by a
//! merge), and taking the extra copies out without changing any file.

use std::collections::{HashMap, HashSet};

use crate::{Error, Integration, Oid, Repository, Result};

/// The most commits checked: a range longer than this isn't a branch.
pub const MOST_DUPLICATE_CHECKS: usize = 2000;

/// One copy of a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateCopy {
    pub oid: Oid,
    pub summary: String,
}

/// The same change made more than once: copies oldest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateGroup {
    pub copies: Vec<DuplicateCopy>,
}

/// How the extra copies can come out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DuplicateFix {
    /// The branch tip is a merge that brought only copies in, and one of
    /// its parents already has every file as the merge does: the branch
    /// goes back to that parent. Nothing is rewritten.
    DropMerge { keep: Oid },
    /// Rebuild the branch on the same base, one commit per change, merges
    /// flattened. Done only if every file comes out the same.
    Rebuild,
    /// No safe way; why.
    None(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Duplicates {
    /// The branch tip checked, so a fix is refused if it has moved.
    pub head: Oid,
    pub groups: Vec<DuplicateGroup>,
    /// Commits that read as copies (same author, time and summary) but
    /// change something different, usually a conflict resolved while
    /// rebasing.
    pub similar: Vec<(DuplicateCopy, DuplicateCopy)>,
    pub fix: DuplicateFix,
    /// How many commits were checked.
    pub checked: usize,
}

const FIELD: char = '\u{1f}';

impl Repository {
    /// The changes the current branch has more than once since `trunk`.
    ///
    /// # Errors
    /// When `trunk` or `HEAD` isn't a commit, the branch has more than
    /// [`MOST_DUPLICATE_CHECKS`] commits since it, or Git fails.
    pub fn duplicate_commits(&self, trunk: &str) -> Result<Duplicates> {
        let git = self.git();
        let run = |args: &[&str]| git.run(&git.command(args).cwd(self.root()));
        if trunk.trim().is_empty() || trunk.starts_with('-') {
            return Err(Error::Refused(format!("“{trunk}” isn't a commit.")));
        }
        let head = self
            .verified_commit("HEAD")
            .ok_or_else(|| Error::Refused("This branch has no commits yet.".to_owned()))?;
        let base = self
            .verified_commit(trunk)
            .ok_or_else(|| Error::Refused(format!("“{trunk}” isn't a commit here.")))?;
        let range = format!("{base}..{head}");
        let total: usize = run(&["rev-list", "--count", &range])?
            .stdout_lossy()
            .trim()
            .parse()
            .unwrap_or(0);
        if total > MOST_DUPLICATE_CHECKS {
            return Err(Error::Refused(format!(
                "This branch has {total} commits since {trunk}, more than Bonsai checks. \
                 Pick a branch closer to it."
            )));
        }
        let commits = self.commits_by_oid(&range)?;
        let patch_ids = self.patch_ids(&range)?;

        // Group by change, oldest first.
        let mut order: Vec<&str> = Vec::new();
        let mut by_patch: HashMap<&str, Vec<DuplicateCopy>> = HashMap::new();
        for (oid, info) in &commits {
            let Some(patch) = patch_ids.get(oid.as_str()) else {
                continue;
            };
            let copies = by_patch.entry(patch.as_str()).or_default();
            if copies.is_empty() {
                order.push(patch.as_str());
            }
            copies.push(DuplicateCopy {
                oid: oid.clone(),
                summary: info.summary.clone(),
            });
        }
        let groups: Vec<DuplicateGroup> = order
            .into_iter()
            .filter_map(|patch| {
                let copies = by_patch.remove(patch)?;
                (copies.len() > 1).then_some(DuplicateGroup { copies })
            })
            .collect();

        // Look-alikes whose changes differ.
        let mut similar = Vec::new();
        let mut seen: HashMap<(&str, &str, &str, &str), &Oid> = HashMap::new();
        for (oid, info) in &commits {
            let key = (
                info.author.as_str(),
                info.email.as_str(),
                info.time.as_str(),
                info.summary.as_str(),
            );
            if let Some(first) = seen.get(&key) {
                if patch_ids.get(first.as_str()) != patch_ids.get(oid.as_str()) {
                    similar.push((
                        DuplicateCopy {
                            oid: (*first).clone(),
                            summary: info.summary.clone(),
                        },
                        DuplicateCopy {
                            oid: oid.clone(),
                            summary: info.summary.clone(),
                        },
                    ));
                }
            } else {
                seen.insert(key, oid);
            }
        }

        let fix = if groups.is_empty() {
            DuplicateFix::None(String::new())
        } else if !similar.is_empty() {
            DuplicateFix::None(
                "Some copies differ from each other, so Bonsai can't remove them safely."
                    .to_owned(),
            )
        } else {
            self.duplicate_fix(&base, &head, &patch_ids)?
        };
        Ok(Duplicates {
            head: Oid::new(head),
            groups,
            similar,
            fix,
            checked: commits.len(),
        })
    }

    /// Takes the extra copies out, as [`Duplicates::fix`] says.
    ///
    /// # Errors
    /// When the branch moved since it was checked, something is in
    /// progress, there are uncommitted changes, or the rebuilt branch
    /// would have different files (then the branch is left as it was).
    pub fn remove_duplicate_commits(&self, trunk: &str, found: &Duplicates) -> Result<()> {
        if self.verified_commit("HEAD").as_deref() != Some(found.head.as_str()) {
            return Err(Error::Refused(
                "The branch changed since it was checked. Check it again.".to_owned(),
            ));
        }
        if self.in_progress().is_some() {
            return Err(Error::Refused(
                "Finish or abort what's in progress first.".to_owned(),
            ));
        }
        let git = self.git();
        let run = |args: &[&str]| git.run(&git.command(args).cwd(self.root()));
        match &found.fix {
            DuplicateFix::DropMerge { keep } => {
                // Same files either way, so this keeps any local changes.
                run(&["reset", "--keep", keep.as_str()])?;
                Ok(())
            }
            DuplicateFix::Rebuild => {
                let dirty = run(&["status", "--porcelain", "--untracked-files=no"])?;
                if !dirty.stdout.is_empty() {
                    return Err(Error::Refused(
                        "Commit or stash your changes first.".to_owned(),
                    ));
                }
                let base = self
                    .verified_commit(trunk)
                    .ok_or_else(|| Error::Refused(format!("“{trunk}” isn't a commit here.")))?;
                let tree = |rev: &str| -> Result<String> {
                    Ok(run(&["rev-parse", &format!("{rev}^{{tree}}")])?
                        .stdout_lossy()
                        .trim()
                        .to_owned())
                };
                let before = tree(found.head.as_str())?;
                let count = |rev: &str| -> Result<String> {
                    Ok(run(&[
                        "rev-list",
                        "--count",
                        "--no-merges",
                        &format!("{base}..{rev}"),
                    ])?
                    .stdout_lossy()
                    .trim()
                    .to_owned())
                };
                let commits_before = count(found.head.as_str())?;
                let outcome = self.integrate_with(
                    vec![
                        "-c".into(),
                        "rebase.rebaseMerges=false".into(),
                        "-c".into(),
                        "rebase.autoSquash=false".into(),
                        "-c".into(),
                        "rebase.updateRefs=false".into(),
                        "rebase".into(),
                        "--keep-base".into(),
                        "--empty=drop".into(),
                        "--no-autostash".into(),
                        base.clone().into(),
                    ],
                    "true",
                    Some("rebase (remove duplicate commits)"),
                );
                let put_back = |why: &str| -> Result<()> {
                    if self.in_progress().is_some() {
                        let _ = run(&["rebase", "--abort"]);
                    }
                    if self.verified_commit("HEAD").as_deref() != Some(found.head.as_str()) {
                        run(&["reset", "--hard", "--quiet", found.head.as_str()])?;
                    }
                    Err(Error::Refused(why.to_owned()))
                };
                match outcome {
                    Ok(Integration::Completed)
                        if tree("HEAD")? == before && count("HEAD")? == commits_before =>
                    {
                        put_back(
                            "Every copy is still needed (a change undone and made again, say), \
                             so Bonsai left the branch as it was.",
                        )
                    }
                    Ok(Integration::Completed) if tree("HEAD")? == before => Ok(()),
                    Ok(Integration::Completed) => put_back(
                        "Rebuilding the branch would change its files (a merge there resolved \
                         something), so Bonsai left it as it was.",
                    ),
                    Ok(Integration::Conflicts) => put_back(
                        "Rebuilding the branch ran into conflicts, so Bonsai left it as it was.",
                    ),
                    Err(error) => {
                        let _ = put_back("");
                        Err(error)
                    }
                }
            }
            DuplicateFix::None(why) => Err(Error::Refused(if why.is_empty() {
                "There are no duplicate commits to remove.".to_owned()
            } else {
                why.clone()
            })),
        }
    }

    fn duplicate_fix(
        &self,
        base: &str,
        head: &str,
        patch_ids: &HashMap<String, String>,
    ) -> Result<DuplicateFix> {
        let git = self.git();
        let run = |args: &[&str]| git.run(&git.command(args).cwd(self.root()));
        let bases = run(&["merge-base", "--all", base, head])?;
        if bases.stdout_lossy().lines().count() > 1 {
            return Ok(DuplicateFix::None(
                "The branch and its base were merged into each other more than once, so \
                 Bonsai can't tell what to keep."
                    .to_owned(),
            ));
        }
        let parents = run(&["rev-list", "--no-walk", "--parents", head])?;
        let parents: Vec<String> = parents
            .stdout_lossy()
            .split_whitespace()
            .skip(1)
            .map(str::to_owned)
            .collect();
        if parents.len() > 1 {
            let tree = |rev: &str| -> Result<String> {
                Ok(run(&["rev-parse", &format!("{rev}^{{tree}}")])?
                    .stdout_lossy()
                    .trim()
                    .to_owned())
            };
            let head_tree = tree(head)?;
            let all: HashSet<&String> = patch_ids.values().collect();
            for parent in &parents {
                if tree(parent)? != head_tree {
                    continue;
                }
                let kept = run(&["rev-list", "--no-merges", &format!("{base}..{parent}")])?;
                let kept: HashSet<&String> = kept
                    .stdout_lossy()
                    .lines()
                    .filter_map(|oid| patch_ids.get(oid.trim()))
                    .collect();
                if all.iter().all(|patch| kept.contains(patch)) {
                    return Ok(DuplicateFix::DropMerge {
                        keep: Oid::new(parent.clone()),
                    });
                }
            }
        }
        Ok(DuplicateFix::Rebuild)
    }

    /// The commit `revision` names, when it names one.
    fn verified_commit(&self, revision: &str) -> Option<String> {
        let git = self.git();
        let output = git
            .run_unchecked(
                &git.command([
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--end-of-options",
                    &format!("{revision}^{{commit}}"),
                ])
                .cwd(self.root()),
            )
            .ok()?;
        output
            .status
            .success()
            .then(|| output.stdout_lossy().trim().to_owned())
    }

    /// The commits in `range` that aren't merges, oldest first.
    fn commits_by_oid(&self, range: &str) -> Result<Vec<(Oid, CommitInfo)>> {
        let git = self.git();
        let output = git.run(
            &git.command([
                "log",
                "--no-merges",
                "--reverse",
                "--topo-order",
                "--no-show-signature",
                "--no-color",
                "--encoding=UTF-8",
                "--format=%H\u{1f}%an\u{1f}%ae\u{1f}%at\u{1f}%s",
                range,
                "--",
            ])
            .cwd(self.root()),
        )?;
        Ok(output
            .stdout_lossy()
            .lines()
            .filter_map(|line| {
                let mut fields = line.split(FIELD);
                let oid = fields.next()?;
                let info = CommitInfo {
                    author: fields.next()?.to_owned(),
                    email: fields.next()?.to_owned(),
                    time: fields.next()?.to_owned(),
                    summary: fields.next().unwrap_or("").to_owned(),
                };
                Some((Oid::new(oid), info))
            })
            .collect())
    }

    /// Each commit's change as `git patch-id --stable` sums it up, by
    /// commit. Commits that change nothing have none.
    fn patch_ids(&self, range: &str) -> Result<HashMap<String, String>> {
        let git = self.git();
        let log = git.run(
            &git.command([
                "-c",
                "diff.noprefix=false",
                "-c",
                "diff.mnemonicPrefix=false",
                "log",
                "--no-merges",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--full-index",
                "--format=commit %H",
                "-p",
                range,
                "--",
            ])
            .cwd(self.root()),
        )?;
        let ids = git.run(
            &git.command(["patch-id", "--stable"])
                .cwd(self.root())
                .stdin(log.stdout),
        )?;
        Ok(ids
            .stdout_lossy()
            .lines()
            .filter_map(|line| {
                let (patch, oid) = line.split_once(' ')?;
                Some((oid.trim().to_owned(), patch.to_owned()))
            })
            .collect())
    }
}

struct CommitInfo {
    author: String,
    email: String,
    time: String,
    summary: String,
}

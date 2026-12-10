//! Finding changes a branch has twice, which pulling after a rebase leaves
//! behind (each commit once as rebased, once as it was, joined by a
//! merge), and taking the extra copies out without changing any file.

use std::collections::{HashMap, HashSet};

use crate::{Error, Oid, Repository, Result};

/// The most commits checked: a range longer than this isn't a branch.
pub const MOST_DUPLICATE_CHECKS: usize = 2000;

/// One copy of a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateCopy {
    pub oid: Oid,
    pub summary: String,
}

/// The same change made more than once: the copy that stays first, then
/// the ones a fix takes out.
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
    /// Rebuild the branch on the same base without the extra copies,
    /// merges flattened, without touching the work tree. Done only if
    /// every file comes out the same.
    Rebuild,
    /// No safe way; why.
    None(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Duplicates {
    /// The branch tip checked, so a fix is refused if it has moved.
    pub head: Oid,
    /// What it was checked against, likewise.
    pub base: Oid,
    pub groups: Vec<DuplicateGroup>,
    /// Commits that read as copies (same author, time and summary) but
    /// change something different, usually a conflict resolved while
    /// rebasing.
    pub similar: Vec<(DuplicateCopy, DuplicateCopy)>,
    pub fix: DuplicateFix,
    /// How many commits were checked.
    pub checked: usize,
    /// The commits a rebuild replays, in order (the branch's own line
    /// first, then what merges brought in), with their change's id.
    picks: Vec<(Oid, Option<String>)>,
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
                "This branch has {total} commits since {trunk}, more than Bonsai checks."
            )));
        }
        let commits = self.commits_by_oid(&range)?;
        let patch_ids = self.patch_ids(&range)?;

        // The branch's own line first, then what merges brought in, each
        // oldest first: the first copy of a change in this order stays.
        let own: Vec<String> = run(&[
            "rev-list",
            "--reverse",
            "--first-parent",
            "--no-merges",
            &range,
        ])?
        .stdout_lossy()
        .lines()
        .map(str::to_owned)
        .collect();
        let own_set: HashSet<&str> = own.iter().map(String::as_str).collect();
        let mut picks: Vec<Oid> = own.iter().map(|oid| Oid::new(oid.clone())).collect();
        picks.extend(
            commits
                .iter()
                .filter(|(oid, _)| !own_set.contains(oid.as_str()))
                .map(|(oid, _)| oid.clone()),
        );
        let info: HashMap<&str, &CommitInfo> = commits
            .iter()
            .map(|(oid, info)| (oid.as_str(), info))
            .collect();

        let mut order: Vec<&str> = Vec::new();
        let mut by_patch: HashMap<&str, Vec<DuplicateCopy>> = HashMap::new();
        for oid in &picks {
            let Some(patch) = patch_ids.get(oid.as_str()) else {
                continue;
            };
            let copies = by_patch.entry(patch.as_str()).or_default();
            if copies.is_empty() {
                order.push(patch.as_str());
            }
            copies.push(DuplicateCopy {
                oid: oid.clone(),
                summary: info
                    .get(oid.as_str())
                    .map_or_default(|info| info.summary.clone()),
            });
        }
        let mut groups: Vec<DuplicateGroup> = order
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
                "Some copies differ from each other, so Bonsai can't remove them safely. \
                 Compare the two versions of the branch to see what changed."
                    .to_owned(),
            )
        } else {
            self.duplicate_fix(&base, &head, &patch_ids)?
        };
        // Going back before a merge keeps the copies that parent has.
        if let DuplicateFix::DropMerge { keep } = &fix {
            let kept: HashSet<String> = run(&["rev-list", &format!("{base}..{keep}")])?
                .stdout_lossy()
                .lines()
                .map(str::to_owned)
                .collect();
            for group in &mut groups {
                group
                    .copies
                    .sort_by_key(|copy| !kept.contains(copy.oid.as_str()));
            }
        }
        let picks = picks
            .into_iter()
            .map(|oid| {
                let patch = patch_ids.get(oid.as_str()).cloned();
                (oid, patch)
            })
            .collect();
        Ok(Duplicates {
            head: Oid::new(head),
            base: Oid::new(base),
            groups,
            similar,
            fix,
            checked: commits.len(),
            picks,
        })
    }

    /// Takes the extra copies out, as [`Duplicates::fix`] says, without
    /// touching the work tree.
    ///
    /// # Errors
    /// When the branch or `trunk` moved since it was checked, something
    /// is in progress, or the branch can't be rebuilt with every file the
    /// same (then it's left as it was).
    pub fn remove_duplicate_commits(&self, trunk: &str, found: &Duplicates) -> Result<()> {
        if self.verified_commit("HEAD").as_deref() != Some(found.head.as_str())
            || self.verified_commit(trunk).as_deref() != Some(found.base.as_str())
        {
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
                let rebuilt = self.rebuild_without_copies(found)?;
                run(&[
                    "update-ref",
                    "-m",
                    "Bonsai: remove duplicate commits",
                    "HEAD",
                    &rebuilt,
                    found.head.as_str(),
                ])?;
                Ok(())
            }
            DuplicateFix::None(why) => Err(Error::Refused(if why.is_empty() {
                "There are no duplicate commits to remove.".to_owned()
            } else {
                why.clone()
            })),
        }
    }

    /// The branch replayed from where it left `base`, one copy of each
    /// change, as new commits in the object store; the work tree, index
    /// and refs are left alone. Commits before the first one that needs
    /// replaying are kept as they are.
    fn rebuild_without_copies(&self, found: &Duplicates) -> Result<String> {
        let git = self.git();
        let run = |args: &[&str]| git.run(&git.command(args).cwd(self.root()));
        let read =
            |args: &[&str]| -> Result<String> { Ok(run(args)?.stdout_lossy().trim().to_owned()) };
        let tree = |rev: &str| read(&["rev-parse", &format!("{rev}^{{tree}}")]);
        let refuse = |why: &str| {
            Err(Error::Refused(format!(
                "{why} Bonsai left the branch as it was."
            )))
        };
        let mut tip = read(&["merge-base", found.base.as_str(), found.head.as_str()])?;
        let mut kept: HashSet<&str> = HashSet::new();
        let mut dropped = 0;
        for (oid, patch) in &found.picks {
            if let Some(patch) = patch
                && !kept.insert(patch.as_str())
            {
                dropped += 1;
                continue;
            }
            let parent = read(&["rev-parse", &format!("{oid}^")])?;
            if parent == tip {
                // Nothing before it changed: the commit stays as it is.
                oid.as_str().clone_into(&mut tip);
                continue;
            }
            let merged = git.run_unchecked(
                &git.command([
                    "merge-tree",
                    "--write-tree",
                    "--no-messages",
                    &format!("--merge-base={parent}"),
                    &tip,
                    oid.as_str(),
                ])
                .cwd(self.root()),
            )?;
            if !merged.status.success() {
                return refuse("Rebuilding the branch without the copies runs into conflicts.");
            }
            let new_tree = merged
                .stdout_lossy()
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_owned();
            if patch.is_some() && new_tree == tree(&tip)? {
                return refuse(&format!(
                    "Commit {} would end up changing nothing without the copies.",
                    &oid.as_str()[..7]
                ));
            }
            tip = self.copy_commit(oid.as_str(), &new_tree, &tip)?;
        }
        if dropped == 0 {
            return refuse("Every copy is still needed.");
        }
        if tree(&tip)? != tree(found.head.as_str())? {
            return refuse(
                "Without the copies the branch's files would come out different, so they're \
                 still needed (a change undone and made again, or a merge that resolved \
                 something).",
            );
        }
        Ok(tip)
    }

    /// A new commit with `tree` on `parent`, by the author and with the
    /// message of `original`. Signed if the repository signs commits.
    fn copy_commit(&self, original: &str, tree: &str, parent: &str) -> Result<String> {
        let git = self.git();
        let raw = git.run(
            &git.command(["cat-file", "commit", original])
                .cwd(self.root()),
        )?;
        let raw = raw.stdout_lossy();
        let (headers, message) = raw.split_once("\n\n").unwrap_or((&raw, ""));
        let author = headers
            .lines()
            .find_map(|line| line.strip_prefix("author "))
            .ok_or_else(|| Error::Refused(format!("Commit {original} has no author.")))?;
        let (name, rest) = author.split_once(" <").unwrap_or((author, ""));
        let (email, date) = rest.split_once("> ").unwrap_or((rest, ""));
        let out = git.run(
            &git.command(["commit-tree", tree, "-p", parent, "-F", "-"])
                .cwd(self.root())
                .env("GIT_AUTHOR_NAME", name)
                .env("GIT_AUTHOR_EMAIL", email)
                .env("GIT_AUTHOR_DATE", date)
                .stdin(message.as_bytes().to_vec()),
        )?;
        Ok(out.stdout_lossy().trim().to_owned())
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
        if bases.stdout_lossy().lines().count() != 1 {
            return Ok(DuplicateFix::None(
                "The branch and the main branch were merged into each other more than once, \
                 so Bonsai can't tell what to keep."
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
                // Everything the other side brought must be a copy: a
                // commit that changes nothing would go unnoticed.
                let dropped = run(&[
                    "rev-list",
                    "--no-merges",
                    head,
                    &format!("^{parent}"),
                    &format!("^{base}"),
                ])?;
                let all_copies = dropped.stdout_lossy().lines().all(|oid| {
                    patch_ids
                        .get(oid.trim())
                        .is_some_and(|patch| kept.contains(patch))
                });
                if all_copies {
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
                "--no-show-signature",
                "--no-relative",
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

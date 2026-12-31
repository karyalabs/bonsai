//! Finding changes a branch has twice, which pulling after a rebase leaves
//! behind (each commit once as rebased, once as it was, joined by a
//! merge), and taking the extra copies out without changing any file.

use std::collections::{HashMap, HashSet};

use crate::pick_onto::{Copied, CopyHints};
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
    /// The commits a rebuild keeps, in the order they're replayed: each
    /// change where it first appears, as its kept copy.
    picks: Vec<Oid>,
    /// How many copies a rebuild leaves out.
    extra: usize,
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

        // Of each change's copies, the one on the branch's own line stays
        // (the first if there are several), else the oldest.
        let own: HashSet<String> = run(&["rev-list", "--first-parent", "--no-merges", &range])?
            .stdout_lossy()
            .lines()
            .map(str::to_owned)
            .collect();
        let mut keeper: HashMap<&str, &Oid> = HashMap::new();
        for (oid, _) in &commits {
            if let Some(patch) = patch_ids.get(oid.as_str()) {
                let kept = keeper.entry(patch.as_str()).or_insert(oid);
                if !own.contains(kept.as_str()) && own.contains(oid.as_str()) {
                    *kept = oid;
                }
            }
        }
        // A rebuild replays in Git's order, each change where it first
        // appears, as its kept copy.
        let mut picks: Vec<Oid> = Vec::new();
        let mut extra = 0;
        let mut copies_of: HashMap<&str, Vec<DuplicateCopy>> = HashMap::new();
        let mut order: Vec<&str> = Vec::new();
        for (oid, info) in &commits {
            let Some(patch) = patch_ids.get(oid.as_str()) else {
                picks.push(oid.clone());
                continue;
            };
            let copies = copies_of.entry(patch.as_str()).or_default();
            if copies.is_empty() {
                order.push(patch.as_str());
                picks.push(keeper[patch.as_str()].clone());
            } else {
                extra += 1;
            }
            let copy = DuplicateCopy {
                oid: oid.clone(),
                summary: info.summary.clone(),
            };
            if keeper[patch.as_str()] == oid {
                copies.insert(0, copy);
            } else {
                copies.push(copy);
            }
        }
        let mut groups: Vec<DuplicateGroup> = order
            .into_iter()
            .filter_map(|patch| {
                let copies = copies_of.remove(patch)?;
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
        Ok(Duplicates {
            head: Oid::new(head),
            base: Oid::new(base),
            groups,
            similar,
            fix,
            checked: commits.len(),
            picks,
            extra,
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
                let (rebuilt, pairs) = self.rebuild_without_copies(found)?;
                run(&[
                    "update-ref",
                    "-m",
                    "Bonsai: remove duplicate commits",
                    "HEAD",
                    &rebuilt,
                    found.head.as_str(),
                ])?;
                self.carry_notes_as_rebase(&pairs);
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
    /// replaying are kept as they are. With it, each replayed commit and
    /// its new id.
    fn rebuild_without_copies(
        &self,
        found: &Duplicates,
    ) -> Result<(String, Vec<(String, String)>)> {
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
        if found.extra == 0 {
            return refuse("Every copy is still needed.");
        }
        let mut tip = read(&["merge-base", found.base.as_str(), found.head.as_str()])?;
        // Commits up to the first one that moves stay as they are.
        let mut rest = found.picks.iter().map(Oid::as_str);
        let mut to_copy: Vec<String> = Vec::new();
        for oid in rest.by_ref() {
            let parent = git.run_unchecked(
                &git.command(["rev-parse", "--verify", "--quiet", &format!("{oid}^1")])
                    .cwd(self.root()),
            )?;
            if parent.status.success() && parent.stdout_lossy().trim() == tip {
                oid.clone_into(&mut tip);
            } else {
                to_copy.push(oid.to_owned());
                break;
            }
        }
        to_copy.extend(rest.map(str::to_owned));
        let hints = CopyHints {
            root: "Bonsai can't rebuild a branch that starts from it.",
            merge: "Bonsai can't rebuild a branch through it.",
            keep_empty: true,
        };
        let pairs = match self.copy_commits(&tip, &to_copy, hints)? {
            Copied::Conflicts { .. } => {
                return refuse("Rebuilding the branch without the copies runs into conflicts.");
            }
            Copied::Done { skipped, .. } if skipped > 0 => {
                return refuse("A commit that isn't a copy would end up changing nothing.");
            }
            Copied::Done {
                tip: rebuilt,
                pairs,
                ..
            } => {
                tip = rebuilt;
                pairs
            }
        };
        if tree(&tip)? != tree(found.head.as_str())? {
            return refuse(
                "Without the copies the branch's files would come out different, so they're \
                 still needed (a change undone and made again, or a merge that resolved \
                 something).",
            );
        }
        Ok((tip, pairs))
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
        if git.version() < crate::merge_preview::REBASE_PREVIEW_SINCE {
            return Ok(DuplicateFix::None(
                "Removing these copies needs Git 2.40 or later.".to_owned(),
            ));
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

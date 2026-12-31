//! Whether a branch would merge cleanly into another, worked out without
//! touching the working tree: what a pull request's merge would meet.

use crate::{Error, Repository, Result, scratch_objects::ScratchObjects};

/// How merging `head` into `base` would go.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergePreview {
    /// Files both sides changed in ways Git can't combine, empty when the
    /// merge is clean.
    pub conflicts: Vec<String>,
    /// Commits on `base` that `head` doesn't have yet.
    pub behind: u32,
    /// Commits on `head` that `base` doesn't have yet: none means `head`
    /// is already merged.
    pub ahead: u32,
}

/// The first Git whose `merge-tree` takes `--merge-base`, which replaying
/// one commit at a time needs.
pub const REBASE_PREVIEW_SINCE: crate::GitVersion = crate::GitVersion::new(2, 40, 0);

/// How many commits [`Repository::rebase_preview`] replays at most.
const REBASE_PREVIEW_LIMIT: usize = 60;

/// How rebasing the current branch onto another would go, commit by
/// commit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RebasePreview {
    /// Commits on the target the branch doesn't have.
    pub behind: usize,
    /// Commits on the branch the target doesn't have, merges and commits
    /// the target already has included.
    pub ahead: usize,
    /// Merges among those, which a rebase that doesn't keep merges
    /// flattens.
    pub merges: usize,
    /// Commits the target already has a copy of, found by their changes
    /// (`--cherry-mark`), which a rebase leaves out unless told to replay
    /// them, oldest first.
    pub copies: Vec<BranchCommit>,
    /// A plain rebase: the copies left out.
    pub plain: Replay,
    /// A rebase that replays the copies too (`--reapply-cherry-picks`),
    /// worked out when some copy isn't all on the target any more.
    pub with_copies: Option<Replay>,
}

/// How replaying the branch's commits in order would go.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Replay {
    /// The commits it would replay, those it then drops included.
    pub commits: usize,
    /// The first one that would stop for conflicts, if any.
    pub stop: Option<RebaseStop>,
    /// Commits replayed without conflicts whose changes the target
    /// already has by then, which a rebase drops for leaving nothing to
    /// commit, oldest first. Commits that were empty to begin with are
    /// kept.
    pub emptied: Vec<BranchCommit>,
    /// Whether every commit was tried: long branches are tried up to a
    /// limit.
    pub complete: bool,
}

impl Replay {
    /// The commits it would replay and keep, when it gets through.
    #[must_use]
    pub fn kept(&self) -> usize {
        self.commits.saturating_sub(self.emptied.len())
    }
}

impl RebasePreview {
    /// Whether the branch already sits on the target with a straight line
    /// of commits, so the rebase changes nothing.
    #[must_use]
    pub fn up_to_date(&self) -> bool {
        self.behind == 0 && self.merges == 0
    }

    /// Whether the branch has nothing of its own, so it just moves to the
    /// target.
    #[must_use]
    pub fn fast_forwards(&self) -> bool {
        self.ahead == 0 && self.behind > 0
    }

    /// The copies the target changed or undid since, which a plain rebase
    /// loses: replayed, they still change something or meet conflicts.
    pub fn changed_copies(&self) -> impl Iterator<Item = &BranchCommit> {
        self.copies
            .iter()
            .filter(|c| matches!(c.check, CopyCheck::Changes | CopyCheck::Conflicts))
    }

    /// How many copies weren't replayed onto the target to check them.
    #[must_use]
    pub fn unchecked_copies(&self) -> usize {
        self.copies
            .iter()
            .filter(|c| c.check == CopyCheck::Unchecked)
            .count()
    }

    /// The replay a rebase would make, replaying the copies or not.
    #[must_use]
    pub fn replay(&self, reapply: bool) -> &Replay {
        match &self.with_copies {
            Some(replay) if reapply => replay,
            _ => &self.plain,
        }
    }
}

/// A commit of the branch, which a rebase may leave out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchCommit {
    pub oid: crate::Oid,
    pub summary: String,
    pub check: CopyCheck,
}

/// What replaying a copy onto the target would do on its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CopyCheck {
    /// The target has all of it: replayed, it changes nothing.
    Same,
    /// The target changed or undid it since: replayed, it still changes
    /// something, so leaving it out loses that here.
    Changes,
    /// Replaying it meets conflicts: the target changed the same lines
    /// since.
    Conflicts,
    /// Not tried, past [`COPIES_CHECKED`], or for commits a rebase drops
    /// for becoming empty.
    #[default]
    Unchecked,
}

/// How many of the commits the target already has
/// [`Repository::rebase_preview`] replays onto it, to see whether the
/// target still has all of each.
pub const COPIES_CHECKED: usize = 40;

/// What replaying one commit onto another would leave.
pub(crate) enum Replayed {
    Tree(String),
    Conflicts(Vec<String>),
}

/// A commit a rebase would stop at, and the files in conflict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebaseStop {
    /// Its place among the commits replayed, from 1.
    pub position: usize,
    pub oid: crate::Oid,
    pub summary: String,
    pub files: Vec<String>,
}

impl Repository {
    /// Replays the current branch's commits onto `onto` one by one with
    /// `git merge-tree` (Git 2.40 or later), as a rebase would, to find
    /// the first that would stop for conflicts. Like a rebase, it leaves
    /// out merges and commits `onto` already has; when some of those
    /// aren't all on `onto` any more, it also tries replaying them, as
    /// `--reapply-cherry-picks` does. Touches no file or branch; the
    /// commits it makes go to a temporary object folder.
    ///
    /// # Errors
    /// When Git can't tell, such as with an older Git, unrelated
    /// histories or a missing revision.
    pub fn rebase_preview(
        &self,
        onto: &str,
        cancel: Option<&crate::CancelToken>,
    ) -> Result<RebasePreview> {
        // Many commands, for a hint: keep them out of the activity log.
        let git = &self.git().without_log();
        if git.version() < REBASE_PREVIEW_SINCE {
            return Err(Error::Refused(
                "Checking a rebase for conflicts needs Git 2.40 or later.".into(),
            ));
        }
        let command = |args: &[&str]| {
            let command = git.command(args).cwd(self.root());
            match cancel {
                Some(token) => command.cancel(token.clone()),
                None => command,
            }
        };
        let count = |range: String, merges: bool| -> Result<usize> {
            let mut args = vec!["rev-list", "--count"];
            if merges {
                args.push("--merges");
            }
            args.push(&range);
            let text = git.run(&command(&args))?.stdout_lossy();
            text.trim()
                .parse()
                .map_err(|_| Error::Refused(format!("Git counted {text:?} commits.")))
        };
        let onto = format!("{onto}^{{commit}}");
        let listed = self.branch_commits(git, &onto, cancel)?;
        let mut preview = RebasePreview {
            behind: count(format!("HEAD..{onto}"), false)?,
            ahead: count(format!("{onto}..HEAD"), false)?,
            merges: count(format!("{onto}..HEAD"), true)?,
            copies: listed.iter().filter(|c| c.1).map(|c| c.0.clone()).collect(),
            ..RebasePreview::default()
        };
        if listed.is_empty() || preview.up_to_date() {
            preview.plain.complete = true;
            return Ok(preview);
        }
        let scratch = ScratchObjects::new(self, git)?;
        let base = git
            .run(&command(&["rev-parse", "--verify", &onto]))?
            .stdout_lossy()
            .trim()
            .to_owned();
        let onto_tree = self.tree_of(git, &base, cancel)?;
        let own: Vec<&BranchCommit> = listed.iter().filter(|c| !c.1).map(|c| &c.0).collect();
        preview.plain = self.replay_in_order(git, &base, &onto_tree, &own, &scratch, cancel)?;
        // A copy the target changed or undid since still changes something
        // replayed onto it, so leaving it out would lose that here.
        for copy in preview.copies.iter_mut().take(COPIES_CHECKED) {
            if cancel.is_some_and(crate::CancelToken::is_cancelled) {
                return Err(Error::Cancelled);
            }
            copy.check =
                match self.replay_commit(git, &base, copy.oid.as_str(), Some(&scratch), cancel)? {
                    Replayed::Tree(tree) if tree == onto_tree => CopyCheck::Same,
                    Replayed::Tree(_) => CopyCheck::Changes,
                    Replayed::Conflicts(_) => CopyCheck::Conflicts,
                };
        }
        if preview.copies.iter().any(|c| c.check != CopyCheck::Same) {
            let all: Vec<&BranchCommit> = listed.iter().map(|c| &c.0).collect();
            preview.with_copies =
                Some(self.replay_in_order(git, &base, &onto_tree, &all, &scratch, cancel)?);
        }
        Ok(preview)
    }

    /// The current branch's own commits a rebase onto `onto` would look
    /// at, oldest first, merges left out, each with whether `onto` has a
    /// copy of it (`--cherry-mark`). Works with any Git.
    fn branch_commits(
        &self,
        git: &crate::Git,
        onto: &str,
        cancel: Option<&crate::CancelToken>,
    ) -> Result<Vec<(BranchCommit, bool)>> {
        let mut command = git
            .command([
                "rev-list",
                "--reverse",
                "--topo-order",
                "--no-merges",
                "--right-only",
                "--cherry-mark",
                "--format=%m%H%x00%s",
                "--no-commit-header",
                &format!("{onto}...HEAD"),
            ])
            .cwd(self.root())
            .env("GIT_NO_LAZY_FETCH", "1");
        if let Some(token) = cancel {
            command = command.cancel(token.clone());
        }
        let listed = git.run(&command)?;
        // `=` marks a commit the target has a copy of, `>` one it lacks.
        Ok(listed
            .stdout_lossy()
            .lines()
            .filter_map(|line| line.split_once('\0'))
            .map(|(oid, summary)| {
                let copy = oid.starts_with('=');
                (
                    BranchCommit {
                        oid: crate::Oid::new(oid.trim_start_matches(['=', '>', '+'])),
                        summary: summary.to_owned(),
                        check: CopyCheck::Unchecked,
                    },
                    copy,
                )
            })
            .collect())
    }

    /// Whether a rebase onto `onto` would leave out commits `onto` has a
    /// copy of: any Git can tell, without checking them.
    ///
    /// # Errors
    /// When Git can't list the branch's commits.
    pub fn rebase_leaves_out_copies(&self, onto: &str) -> Result<bool> {
        let git = &self.git().without_log();
        Ok(self
            .branch_commits(git, &format!("{onto}^{{commit}}"), None)?
            .iter()
            .any(|c| c.1))
    }

    fn tree_of(
        &self,
        git: &crate::Git,
        commit: &str,
        cancel: Option<&crate::CancelToken>,
    ) -> Result<String> {
        let mut command = git
            .command(["rev-parse", "--verify", &format!("{commit}^{{tree}}")])
            .cwd(self.root());
        if let Some(token) = cancel {
            command = command.cancel(token.clone());
        }
        Ok(git.run(&command)?.stdout_lossy().trim().to_owned())
    }

    /// Replays `commits` in order onto `base`, whose tree is `base_tree`,
    /// as a rebase would: up to [`REBASE_PREVIEW_LIMIT`] of them, stopping
    /// at the first that meets conflicts.
    fn replay_in_order(
        &self,
        git: &crate::Git,
        base: &str,
        base_tree: &str,
        commits: &[&BranchCommit],
        scratch: &ScratchObjects,
        cancel: Option<&crate::CancelToken>,
    ) -> Result<Replay> {
        let mut replay = Replay {
            commits: commits.len(),
            complete: commits.len() <= REBASE_PREVIEW_LIMIT,
            ..Replay::default()
        };
        let mut base = base.to_owned();
        let mut base_tree = base_tree.to_owned();
        for (index, commit) in commits.iter().take(REBASE_PREVIEW_LIMIT).enumerate() {
            if cancel.is_some_and(crate::CancelToken::is_cancelled) {
                return Err(Error::Cancelled);
            }
            let oid = commit.oid.as_str();
            match self.replay_commit(git, &base, oid, Some(scratch), cancel)? {
                // Nothing left to change: a rebase drops it, unless it was
                // empty to begin with, which it keeps.
                Replayed::Tree(tree)
                    if tree == base_tree
                        && self.tree_of(git, oid, cancel)?
                            != self.tree_of(git, &format!("{oid}^"), cancel)? =>
                {
                    replay.emptied.push((*commit).clone());
                }
                Replayed::Tree(tree) => {
                    let mut command = scratch
                        .apply(git.command([
                            "commit-tree",
                            &tree,
                            "-p",
                            &base,
                            "-m",
                            "replayed",
                            "--no-gpg-sign",
                        ]))
                        .cwd(self.root())
                        .env("GIT_AUTHOR_NAME", "Bonsai")
                        .env("GIT_AUTHOR_EMAIL", "bonsai@localhost")
                        .env("GIT_AUTHOR_DATE", "@0 +0000")
                        .env("GIT_COMMITTER_NAME", "Bonsai")
                        .env("GIT_COMMITTER_EMAIL", "bonsai@localhost")
                        .env("GIT_COMMITTER_DATE", "@0 +0000");
                    if let Some(token) = cancel {
                        command = command.cancel(token.clone());
                    }
                    git.run(&command)?
                        .stdout_lossy()
                        .trim()
                        .clone_into(&mut base);
                    base_tree = tree;
                }
                Replayed::Conflicts(files) => {
                    replay.stop = Some(RebaseStop {
                        position: index + 1,
                        oid: commit.oid.clone(),
                        summary: commit.summary.clone(),
                        files,
                    });
                    return Ok(replay);
                }
            }
        }
        Ok(replay)
    }

    /// Replays the non-merge commit `oid` onto `base` with `git merge-tree
    /// --merge-base` (Git 2.40 or later), as cherry-picking it there
    /// would: the tree it would leave, or the files in conflict. With
    /// `scratch`, the objects it writes go there, and a partial clone
    /// fetches nothing.
    pub(crate) fn replay_commit(
        &self,
        git: &crate::Git,
        base: &str,
        oid: &str,
        scratch: Option<&ScratchObjects>,
        cancel: Option<&crate::CancelToken>,
    ) -> Result<Replayed> {
        self.replay_run(git, base, (oid, oid), scratch, cancel)
    }

    /// [`Self::replay_commit`] for the commits from `first` to `last`, each
    /// the parent of the next, as one change.
    pub(crate) fn replay_run(
        &self,
        git: &crate::Git,
        base: &str,
        (first, last): (&str, &str),
        scratch: Option<&ScratchObjects>,
        cancel: Option<&crate::CancelToken>,
    ) -> Result<Replayed> {
        let mut command = git
            .command([
                "merge-tree",
                "--write-tree",
                "-z",
                "--name-only",
                "--no-messages",
                &format!("--merge-base={first}^"),
                base,
                last,
            ])
            .cwd(self.root());
        if let Some(token) = cancel {
            command = command.cancel(token.clone());
        }
        if let Some(scratch) = scratch {
            command = scratch.apply(command).env("GIT_NO_LAZY_FETCH", "1");
        }
        let merge = git.run_unchecked(&command)?;
        let fields: Vec<&[u8]> = merge.stdout.split(|&b| b == 0).collect();
        let tree = fields
            .first()
            .map(|tree| String::from_utf8_lossy(tree).trim().to_owned())
            .filter(|tree| tree.len() >= 40 && tree.chars().all(|c| c.is_ascii_hexdigit()));
        match (merge.status.code(), tree) {
            (Some(0), Some(tree)) => Ok(Replayed::Tree(tree)),
            (Some(1), Some(_)) => {
                let mut files: Vec<String> = Vec::new();
                for file in fields[1..].iter().take_while(|f| !f.is_empty()) {
                    let file = String::from_utf8_lossy(file).into_owned();
                    if !files.contains(&file) {
                        files.push(file);
                    }
                }
                if files.is_empty() {
                    Err(Error::Failed {
                        record: Box::new(merge.record),
                    })
                } else {
                    Ok(Replayed::Conflicts(files))
                }
            }
            _ => Err(Error::Failed {
                record: Box::new(merge.record),
            }),
        }
    }

    /// Works out what merging `head` into `base` would meet, with
    /// `git merge-tree` (Git 2.38 or later), which moves no branch and
    /// touches no file; its objects go to a scratch store. In a partial clone it fetches
    /// nothing, and fails instead where it would need to.
    ///
    /// # Errors
    /// When Git can't tell, such as for a missing revision, one that isn't
    /// a commit, unrelated histories, or an older Git.
    pub fn merge_preview(&self, base: &str, head: &str) -> Result<MergePreview> {
        let git = self.git();
        let (base, head) = (format!("{base}^{{commit}}"), format!("{head}^{{commit}}"));
        // The trial merge's objects go to a scratch store, so they aren't
        // left in the repository as lost files.
        let scratch = ScratchObjects::new(self, git)?;
        let conflicts = self.trial_conflicts(&scratch, &base, &head)?;
        let count = git.run(
            &git.command([
                "rev-list",
                "--left-right",
                "--count",
                &format!("{base}...{head}"),
            ])
            .cwd(self.root()),
        )?;
        let counts = count.stdout_lossy();
        let mut counts = counts.split_whitespace().map(|n| n.parse().unwrap_or(0));
        let behind = counts.next().unwrap_or(0);
        let ahead = counts.next().unwrap_or(0);
        Ok(MergePreview {
            conflicts,
            behind,
            ahead,
        })
    }

    /// The files a trial merge of `head` into `base` (commits) conflicts
    /// in, empty when it merges cleanly; its objects go to `scratch`.
    pub(crate) fn trial_conflicts(
        &self,
        scratch: &ScratchObjects,
        base: &str,
        head: &str,
    ) -> Result<Vec<String>> {
        match self.trial_merge(self.git(), scratch, base, head, None)? {
            TrialMerge::Clean(_) => Ok(Vec::new()),
            TrialMerge::Conflicts(files) => Ok(files),
            TrialMerge::Failed(record) => Err(Error::Failed { record }),
        }
    }

    /// A trial merge of `head` into `base` (commits) with `git merge-tree`,
    /// its objects going to `scratch`. An error only when Git couldn't run
    /// or was cancelled; a merge Git couldn't do is [`TrialMerge::Failed`].
    pub(crate) fn trial_merge(
        &self,
        git: &crate::Git,
        scratch: &ScratchObjects,
        base: &str,
        head: &str,
        cancel: Option<&crate::CancelToken>,
    ) -> Result<TrialMerge> {
        let mut command = scratch.apply(
            git.command([
                "merge-tree",
                "--write-tree",
                "-z",
                "--name-only",
                "--no-messages",
                base,
                head,
            ])
            .env("GIT_NO_LAZY_FETCH", "1")
            .cwd(self.root()),
        );
        if let Some(cancel) = cancel {
            command = command.cancel(cancel.clone());
        }
        let merge = git.run_unchecked(&command)?;
        // 0 is a clean merge and 1 one with conflicts, after the tree it
        // wrote; anything else, or a 1 without that, is a failure.
        let fields: Vec<&[u8]> = merge.stdout.split(|&b| b == 0).collect();
        let tree = fields
            .first()
            .filter(|tree| tree.len() >= 40 && tree.iter().all(u8::is_ascii_hexdigit))
            .map(|tree| String::from_utf8_lossy(tree).into_owned());
        Ok(match (merge.status.code(), tree) {
            (Some(0), Some(tree)) => TrialMerge::Clean(tree),
            (Some(1), Some(_)) => {
                let mut files: Vec<String> = Vec::new();
                for file in fields[1..].iter().take_while(|f| !f.is_empty()) {
                    let file = String::from_utf8_lossy(file).into_owned();
                    if !files.contains(&file) {
                        files.push(file);
                    }
                }
                if files.is_empty() {
                    TrialMerge::Failed(Box::new(merge.record))
                } else {
                    TrialMerge::Conflicts(files)
                }
            }
            _ => TrialMerge::Failed(Box::new(merge.record)),
        })
    }
}

/// How a trial merge went.
pub(crate) enum TrialMerge {
    /// The merged tree.
    Clean(String),
    /// The files it conflicts in.
    Conflicts(Vec<String>),
    /// Git couldn't merge, such as for unrelated histories or an object a
    /// partial clone doesn't have.
    Failed(Box<crate::CommandRecord>),
}

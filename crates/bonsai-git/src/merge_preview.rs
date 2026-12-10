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
    /// The commits the rebase would replay.
    pub commits: usize,
    /// Commits on the target the branch doesn't have.
    pub behind: usize,
    /// Commits on the branch the target doesn't have, merges and commits
    /// the target already has included.
    pub ahead: usize,
    /// Merges among those, which a rebase that doesn't keep merges
    /// flattens.
    pub merges: usize,
    /// The first one that would stop for conflicts, if any.
    pub stop: Option<RebaseStop>,
    /// Whether every commit was tried: long branches are tried up to a
    /// limit.
    pub complete: bool,
    /// Commits the target already has a copy of, found by their changes
    /// (`--cherry-mark`), which a rebase leaves out, oldest first.
    pub left_out: Vec<LeftOut>,
    /// Commits replayed without conflicts whose changes the target already
    /// has by then, which a rebase drops for leaving nothing to commit,
    /// oldest first. Commits that were empty to begin with are kept.
    pub emptied: Vec<LeftOut>,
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
}

/// A commit a rebase would leave out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeftOut {
    pub oid: crate::Oid,
    pub summary: String,
    /// Whether replaying it onto the target would still change something,
    /// or meet conflicts: the target has a copy, but changed or undid it
    /// since, so leaving it out loses some of it here. Always `false` for
    /// [`RebasePreview::emptied`], and for commits past
    /// [`LEFT_OUT_CHECKED`].
    pub still_changes: bool,
}

/// How many of the commits the target already has
/// [`Repository::rebase_preview`] replays onto it, to see whether the
/// target still has all of each.
pub const LEFT_OUT_CHECKED: usize = 20;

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
    /// out merges and commits `onto` already has. Touches no file or
    /// branch; the commits it makes go to a temporary object folder.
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
        // `=` marks a commit the target has a copy of, which a rebase
        // leaves out unless told to reapply it; `>` one it replays.
        let listed = git.run(
            &command(&[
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
            .env("GIT_NO_LAZY_FETCH", "1"),
        )?;
        let listed = listed.stdout_lossy();
        let mut commits: Vec<(&str, &str)> = Vec::new();
        let mut copies: Vec<(&str, &str)> = Vec::new();
        for line in listed.lines() {
            let Some((oid, summary)) = line.split_once('\0') else {
                continue;
            };
            match oid.strip_prefix('=') {
                Some(oid) => copies.push((oid, summary)),
                None => commits.push((oid.trim_start_matches(['>', '+']), summary)),
            }
        }
        let mut preview = RebasePreview {
            commits: commits.len(),
            behind: count(format!("HEAD..{onto}"), false)?,
            ahead: count(format!("{onto}..HEAD"), false)?,
            merges: count(format!("{onto}..HEAD"), true)?,
            stop: None,
            complete: commits.len() <= REBASE_PREVIEW_LIMIT,
            left_out: copies
                .iter()
                .map(|(oid, summary)| LeftOut {
                    oid: crate::Oid::new(*oid),
                    summary: (*summary).to_owned(),
                    still_changes: false,
                })
                .collect(),
            emptied: Vec::new(),
        };
        if (commits.is_empty() && copies.is_empty()) || preview.up_to_date() {
            return Ok(preview);
        }
        let scratch = ScratchObjects::new(self, git)?;
        let mut base = git
            .run(&command(&["rev-parse", "--verify", &onto]))?
            .stdout_lossy()
            .trim()
            .to_owned();
        let tree_of = |commit: &str| -> Result<String> {
            Ok(git
                .run(&command(&[
                    "rev-parse",
                    "--verify",
                    &format!("{commit}^{{tree}}"),
                ]))?
                .stdout_lossy()
                .trim()
                .to_owned())
        };
        let onto_tree = tree_of(&base)?;
        // A copy the target changed or undid since still changes something
        // replayed onto it, so leaving it out would lose that here.
        for left_out in preview.left_out.iter_mut().take(LEFT_OUT_CHECKED) {
            if cancel.is_some_and(crate::CancelToken::is_cancelled) {
                return Err(Error::Cancelled);
            }
            left_out.still_changes = match self.replay_commit(
                git,
                &base,
                left_out.oid.as_str(),
                Some(&scratch),
                cancel,
            )? {
                Replayed::Tree(tree) => tree != onto_tree,
                Replayed::Conflicts(_) => true,
            };
        }
        let mut base_tree = onto_tree;
        for (index, (oid, summary)) in commits.iter().take(REBASE_PREVIEW_LIMIT).enumerate() {
            if cancel.is_some_and(crate::CancelToken::is_cancelled) {
                return Err(Error::Cancelled);
            }
            match self.replay_commit(git, &base, oid, Some(&scratch), cancel)? {
                // Nothing left to change: a rebase drops it, unless it was
                // empty to begin with, which it keeps.
                Replayed::Tree(tree)
                    if tree == base_tree && tree_of(oid)? != tree_of(&format!("{oid}^"))? =>
                {
                    preview.emptied.push(LeftOut {
                        oid: crate::Oid::new(*oid),
                        summary: (*summary).to_owned(),
                        still_changes: false,
                    });
                }
                Replayed::Tree(tree) => {
                    let made = git.run(
                        &scratch
                            .apply(command(&[
                                "commit-tree",
                                &tree,
                                "-p",
                                &base,
                                "-m",
                                "replayed",
                                "--no-gpg-sign",
                            ]))
                            .env("GIT_AUTHOR_NAME", "Bonsai")
                            .env("GIT_AUTHOR_EMAIL", "bonsai@localhost")
                            .env("GIT_AUTHOR_DATE", "@0 +0000")
                            .env("GIT_COMMITTER_NAME", "Bonsai")
                            .env("GIT_COMMITTER_EMAIL", "bonsai@localhost")
                            .env("GIT_COMMITTER_DATE", "@0 +0000"),
                    )?;
                    made.stdout_lossy().trim().clone_into(&mut base);
                    base_tree = tree;
                }
                Replayed::Conflicts(files) => {
                    preview.stop = Some(RebaseStop {
                        position: index + 1,
                        oid: crate::Oid::new(*oid),
                        summary: (*summary).to_owned(),
                        files,
                    });
                    return Ok(preview);
                }
            }
        }
        Ok(preview)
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
        let mut command = git
            .command([
                "merge-tree",
                "--write-tree",
                "-z",
                "--name-only",
                "--no-messages",
                &format!("--merge-base={oid}^"),
                base,
                oid,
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
    /// touches no file; it only adds objects. In a partial clone it fetches
    /// nothing, and fails instead where it would need to.
    ///
    /// # Errors
    /// When Git can't tell, such as for a missing revision, one that isn't
    /// a commit, unrelated histories, or an older Git.
    pub fn merge_preview(&self, base: &str, head: &str) -> Result<MergePreview> {
        let git = self.git();
        let (base, head) = (format!("{base}^{{commit}}"), format!("{head}^{{commit}}"));
        let merge = git.run_unchecked(
            &git.command([
                "merge-tree",
                "--write-tree",
                "-z",
                "--name-only",
                "--no-messages",
                &base,
                &head,
            ])
            .env("GIT_NO_LAZY_FETCH", "1")
            .cwd(self.root()),
        )?;
        // 0 is a clean merge and 1 one with conflicts, after the tree it
        // wrote; anything else, or a 1 without that, is a failure.
        let fields: Vec<&[u8]> = merge.stdout.split(|&b| b == 0).collect();
        let wrote_tree = fields
            .first()
            .is_some_and(|tree| tree.len() >= 40 && tree.iter().all(u8::is_ascii_hexdigit));
        let conflicts = match merge.status.code() {
            Some(0) if wrote_tree => Vec::new(),
            Some(1) if wrote_tree => {
                let mut files: Vec<String> = Vec::new();
                for file in fields[1..].iter().take_while(|f| !f.is_empty()) {
                    let file = String::from_utf8_lossy(file).into_owned();
                    if !files.contains(&file) {
                        files.push(file);
                    }
                }
                if files.is_empty() {
                    return Err(Error::Failed {
                        record: Box::new(merge.record),
                    });
                }
                files
            }
            _ => {
                return Err(Error::Failed {
                    record: Box::new(merge.record),
                });
            }
        };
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
}

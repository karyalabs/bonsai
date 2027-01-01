//! Merge, rebase, cherry-pick, revert and reset, and continuing, skipping or
//! aborting an operation that stopped (CONTEXT.md: Operation in progress).

use std::{
    collections::HashMap,
    ffi::OsString,
    fmt::Write as _,
    path::{Path, PathBuf},
};

use crate::{Error, GitVersion, InProgress, Repository, Result, comment_char::with_comment_char};

/// Since when `git rebase --update-refs` moves branches stacked on the
/// commits it replays.
pub const UPDATE_REFS_SINCE: GitVersion = GitVersion::new(2, 38, 0);

/// How a merge may combine histories.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MergeMode {
    /// Fast-forward when possible, otherwise create a merge commit.
    #[default]
    Default,
    FastForwardOnly,
    /// Always create a merge commit.
    NoFastForward,
    /// Stage the combined changes as one new commit's, without committing
    /// or recording the merge.
    Squash,
}

/// How a merge settles lines both sides changed, and whether it commits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MergeOptions {
    /// Settles lines both sides changed with this side's version instead
    /// of stopping with a conflict (`-X ours` or `-X theirs`). Changes
    /// that don't clash still come in from both sides.
    pub prefer: Option<Side>,
    /// Treats lines that differ only in spaces and tabs as unchanged
    /// (`-X ignore-space-change`), so reindenting doesn't conflict.
    pub ignore_space: bool,
    /// Stops with the merge staged and in progress, to look over or
    /// adjust before committing. Forces a merge commit, since a
    /// fast-forward has nothing to stop before.
    pub no_commit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetMode {
    /// Move the branch only; changes stay staged.
    Soft,
    /// Move the branch and the index; changes stay in the work tree.
    Mixed,
    /// Move the branch and discard every uncommitted change.
    Hard,
}

/// Why a merge was refused: the histories share no commit. Retrying with
/// `unrelated` set joins them.
pub const UNRELATED_HISTORIES: &str = "These histories share no commit, so Git won't join them on its own. Merge Anyway joins them, keeping both sets of files.";

/// Why a merge of several branches stopped: they conflict, and Git merges
/// several at once only when nothing needs resolving by hand. Nothing was
/// changed.
pub const OCTOPUS_CONFLICT: &str = "These branches conflict, so they can't be merged in one go. Nothing was changed: merge them one at a time to resolve the conflicts.";

/// Why a merge of several branches was refused: one of them shares no
/// history with the branch, which Git can only join one at a time.
pub const UNRELATED_IN_SEVERAL: &str = "One of these branches shares no history with this one, and Git can only join such a branch on its own. Merge it by itself first, then the others.";

/// How an integration ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Integration {
    Completed,
    /// Stopped with conflicts; the operation is in progress.
    Conflicts,
}

/// Which side's version resolves a conflict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Ours,
    Theirs,
}

impl Side {
    /// What the side means to a person during `operation`. During a rebase
    /// "ours" is the branch being rebased onto, and "theirs" the user's own
    /// commit being replayed.
    #[must_use]
    pub fn label(self, operation: Option<InProgress>) -> &'static str {
        match (self, operation) {
            (Self::Ours, Some(InProgress::Rebase)) => "Keep Upstream Version",
            (Self::Theirs, Some(InProgress::Rebase)) => "Keep Your Commit's Version",
            (Self::Ours, _) => "Keep Current Branch's Version",
            (Self::Theirs, _) => "Keep Incoming Version",
        }
    }

    fn flag(self) -> &'static str {
        match self {
            Self::Ours => "--ours",
            Self::Theirs => "--theirs",
        }
    }
}

/// What can be done with an operation in progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationAction {
    Continue,
    Skip,
    Abort,
}

impl OperationAction {
    /// Whether this action applies to `operation`.
    #[must_use]
    pub fn applies_to(self, operation: InProgress) -> bool {
        !matches!(
            (self, operation),
            (Self::Skip, InProgress::Merge | InProgress::Bisect)
                | (Self::Continue, InProgress::Bisect)
        )
    }
}

/// How a cherry-pick applies its commits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CherryPick {
    /// Adds "(cherry picked from commit …)" to each message, so the copy
    /// can be traced back to its original.
    pub record_origin: bool,
    /// Applies the changes to the work tree and index and makes no commit,
    /// to edit or combine them before committing.
    pub no_commit: bool,
    /// The commits are merges: take what each merged in, measured from its
    /// first parent. Git refuses this for a commit that isn't a merge.
    pub mainline: bool,
}

impl Repository {
    /// Runs an integrating command; a stop with conflicts is not an error.
    pub(crate) fn integrate(&self, args: Vec<OsString>) -> Result<Integration> {
        self.integrate_with(args, "true", None)
    }

    /// [`Self::integrate`] with a command that writes a rebase's todo list,
    /// and optionally the action its reflog entries name.
    pub(crate) fn integrate_with(
        &self,
        args: Vec<OsString>,
        sequence_editor: &str,
        reflog_action: Option<&str>,
    ) -> Result<Integration> {
        self.integrate_in(args, sequence_editor, reflog_action, false)
    }

    /// [`Self::integrate_with`], with Git's messages in English when
    /// `english`, for a caller that reads them.
    pub(crate) fn integrate_in(
        &self,
        args: Vec<OsString>,
        sequence_editor: &str,
        reflog_action: Option<&str>,
        english: bool,
    ) -> Result<Integration> {
        let mut command = self
            .git()
            .command(args.clone())
            .cwd(self.root())
            // Accept Git's prepared messages instead of opening an editor.
            .env("GIT_EDITOR", "true")
            .env("GIT_SEQUENCE_EDITOR", sequence_editor);
        if let Some(action) = reflog_action {
            command = command.env("GIT_REFLOG_ACTION", action);
        }
        if english {
            command = command.env("LC_MESSAGES", "C").env("LANGUAGE", "C");
        }
        let result = self.git().run(&command);
        // A rebase it left in progress goes on with the same comment
        // character, and the message it stopped with shows as any other.
        self.remember_comment_char(&args);
        match result {
            Ok(_) => Ok(Integration::Completed),
            Err(error @ Error::Failed { .. }) => {
                if self.in_progress().is_some() && self.has_conflicts()? {
                    Ok(Integration::Conflicts)
                } else {
                    Err(error)
                }
            }
            Err(error) => Err(error),
        }
    }

    fn has_conflicts(&self) -> Result<bool> {
        let output = self.git().run(
            &self
                .git()
                .command(["diff", "--name-only", "--diff-filter=U", "-z"])
                .cwd(self.root()),
        )?;
        Ok(!output.stdout.is_empty())
    }

    /// Merges `revision` into the current branch.
    pub fn merge(&self, revision: &str, mode: MergeMode) -> Result<Integration> {
        self.merge_all(&[revision], mode, false)
    }

    /// Merges every one of `revisions` into the current branch: one merge
    /// commit with them all as parents (an octopus merge) when there are
    /// several. `unrelated` joins histories that share no commit.
    ///
    /// # Errors
    /// [`UNRELATED_HISTORIES`] when a revision shares no history with the
    /// branch and `unrelated` is false; [`OCTOPUS_CONFLICT`] when several
    /// revisions conflict, which Git gives up on without changing anything.
    pub fn merge_all(
        &self,
        revisions: &[&str],
        mode: MergeMode,
        unrelated: bool,
    ) -> Result<Integration> {
        self.merge_with(revisions, mode, unrelated, MergeOptions::default())
    }

    /// The message Git writes for merging `revisions`, when one of them is a
    /// branch's full name: Git would put that in the message as it is.
    fn merge_message(&self, revisions: &[&str]) -> Result<Option<String>> {
        const HEADS: &str = "refs/heads/";
        const REMOTES: &str = "refs/remotes/";
        if !revisions
            .iter()
            .any(|r| r.starts_with(HEADS) || r.starts_with(REMOTES))
        {
            return Ok(None);
        }
        let mut list = String::new();
        for revision in revisions {
            let full = self
                .run_git_unchecked(["rev-parse", "-q", "--symbolic-full-name", revision, "--"])?
                .stdout_lossy();
            let full = full.lines().next().unwrap_or_default().to_owned();
            let what = if let Some(name) = full.strip_prefix(HEADS) {
                format!("branch '{name}'")
            } else if let Some(name) = full.strip_prefix(REMOTES) {
                format!("remote-tracking branch '{name}'")
            } else if let Some(name) = full.strip_prefix("refs/tags/") {
                format!("tag '{name}'")
            } else {
                format!("commit '{revision}'")
            };
            let commit =
                self.run_git(["rev-parse", "--verify", &format!("{revision}^{{commit}}")])?;
            let _ = writeln!(list, "{}\t\t{what} of .", commit.stdout_lossy().trim());
        }
        let output = self.git().run(
            &self
                .git()
                .command(["fmt-merge-msg", "--no-log"])
                .cwd(self.root())
                .stdin(list),
        )?;
        Ok(Some(output.stdout_lossy().trim().to_owned()))
    }

    /// [`Self::merge_all`] with `options` on how to settle clashing lines
    /// and whether to commit.
    ///
    /// With `no_commit`, a merge that went through returns
    /// [`Integration::Completed`] though it is still in progress, staged
    /// and waiting for its commit (or [`OperationAction::Continue`]). It
    /// forces a merge commit even where `merge.ff=only` is set.
    ///
    /// # Errors
    /// As [`Self::merge_all`]; also refuses `no_commit` with a squash or
    /// fast-forward-only merge, which never commit a merge anyway, and any
    /// option with several revisions, where Git's octopus merge ignores
    /// them.
    pub fn merge_with(
        &self,
        revisions: &[&str],
        mode: MergeMode,
        unrelated: bool,
        options: MergeOptions,
    ) -> Result<Integration> {
        if options.no_commit && matches!(mode, MergeMode::FastForwardOnly | MergeMode::Squash) {
            return Err(Error::Refused(
                "Only a merge with a merge commit can stop before committing.".to_owned(),
            ));
        }
        if revisions.is_empty() {
            return Err(Error::Refused("Choose a branch to merge.".to_owned()));
        }
        if revisions.len() > 1 && options != MergeOptions::default() {
            return Err(Error::Refused(
                "Merge options apply to merging one branch at a time.".to_owned(),
            ));
        }
        let several = revisions.len() > 1;
        if several && matches!(mode, MergeMode::FastForwardOnly | MergeMode::Squash) {
            return Err(Error::Refused(
                "Several branches are merged with a merge commit; they can't be fast-forwarded or squashed together."
                    .to_owned(),
            ));
        }
        // Git's octopus merge can't join an unrelated history: it would
        // stop half done, with that branch named a parent but none of its
        // files staged.
        if several && unrelated {
            return Err(Error::Refused(UNRELATED_IN_SEVERAL.to_owned()));
        }
        let mut args: Vec<OsString> = vec!["merge".into(), "--no-edit".into()];
        match mode {
            MergeMode::Default => {}
            MergeMode::FastForwardOnly => args.push("--ff-only".into()),
            MergeMode::NoFastForward => args.push("--no-ff".into()),
            MergeMode::Squash => args.push("--squash".into()),
        }
        if options.no_commit {
            args.push("--no-commit".into());
            if mode == MergeMode::Default {
                args.push("--no-ff".into());
            }
        }
        match options.prefer {
            Some(Side::Ours) => args.extend(["-X".into(), "ours".into()]),
            Some(Side::Theirs) => args.extend(["-X".into(), "theirs".into()]),
            None => {}
        }
        if options.ignore_space {
            args.extend(["-X".into(), "ignore-space-change".into()]);
        }
        if mode != MergeMode::Squash
            && let Some(message) = self.merge_message(revisions)?
        {
            args.extend(["-m".into(), message.into()]);
        }
        if unrelated {
            args.push("--allow-unrelated-histories".into());
        }
        args.extend(revisions.iter().map(OsString::from));
        // Git prints some of these on stdout and some on stderr.
        let said = |record: &crate::CommandRecord, text: &str| {
            record.stderr.contains(text) || record.stdout.contains(text)
        };
        let result = self.integrate_in(args, "true", None, true);
        if several {
            // Whatever stopped it, leave nothing half done: Git can leave
            // an octopus merge in progress with no conflict to resolve,
            // and resolving one with several heads at once is a puzzle.
            // Merging one at a time is the way through either way.
            let stopped = match &result {
                Ok(Integration::Conflicts) => true,
                Err(Error::Failed { .. }) => self.in_progress().is_some(),
                _ => false,
            };
            if stopped {
                self.git()
                    .run(&self.git().command(["merge", "--abort"]).cwd(self.root()))?;
                if !matches!(&result, Err(Error::Failed { record }) if said(record, "Unable to find common commit"))
                {
                    return Err(Error::Refused(OCTOPUS_CONFLICT.to_owned()));
                }
                return Err(Error::Refused(UNRELATED_IN_SEVERAL.to_owned()));
            }
        }
        match result {
            Err(Error::Failed { record })
                if said(&record, "refusing to merge unrelated histories") =>
            {
                Err(Error::Refused(
                    if several {
                        UNRELATED_IN_SEVERAL
                    } else {
                        UNRELATED_HISTORIES
                    }
                    .to_owned(),
                ))
            }
            // Git gives up on several branches that conflict and puts
            // everything back as it was. The same last line also follows
            // local changes in the way, which aren't a conflict.
            Err(Error::Failed { record })
                if several
                    && (said(&record, "Should not be doing an octopus")
                        || (said(&record, "Merge with strategy octopus failed")
                            && said(&record, "conflict"))) =>
            {
                Err(Error::Refused(OCTOPUS_CONFLICT.to_owned()))
            }
            // A squash merge records no merge in progress, so its conflicts
            // are only in the work tree.
            Err(error @ Error::Failed { .. }) if mode == MergeMode::Squash => {
                if self.has_conflicts()? {
                    Ok(Integration::Conflicts)
                } else {
                    Err(error)
                }
            }
            other => other,
        }
    }

    /// Replays the current branch's own commits on top of `onto`, keeping
    /// its merges when [`BranchMerges::keep_by_default`] says so.
    pub fn rebase(&self, onto: &str) -> Result<Integration> {
        let keep = self.branch_merges(onto)?.keep_by_default();
        self.rebase_keeping_merges(onto, keep)
    }

    /// [`Self::rebase`], keeping merge commits (`--rebase-merges`) or
    /// flattening them, whatever `rebase.rebaseMerges` says.
    pub fn rebase_keeping_merges(&self, onto: &str, keep_merges: bool) -> Result<Integration> {
        self.rebase_with(onto, keep_merges, false)
    }

    /// [`Self::rebase_keeping_merges`], replaying even the commits `onto`
    /// already has a copy of when `reapply_copies` is set
    /// (`--reapply-cherry-picks`), instead of leaving them out unseen.
    /// Git still drops each one whose changes are all on `onto`, so only
    /// copies `onto` changed or undid since are kept.
    pub fn rebase_with(
        &self,
        onto: &str,
        keep_merges: bool,
        reapply_copies: bool,
    ) -> Result<Integration> {
        if onto.starts_with('-') {
            return Err(Error::Refused(format!("{onto} isn't a branch or commit.")));
        }
        let mut args: Vec<OsString> = if keep_merges {
            vec!["rebase".into(), "--rebase-merges=no-rebase-cousins".into()]
        } else {
            // Older Git has no --no-rebase-merges, and ignores the setting.
            vec![
                "-c".into(),
                "rebase.rebaseMerges=false".into(),
                "rebase".into(),
            ]
        };
        if reapply_copies {
            // Dropping what becomes empty is the default, but said here so
            // copies the target has all of are still left out.
            args.extend(["--reapply-cherry-picks".into(), "--empty=drop".into()]);
        }
        args.push(onto.into());
        let comment = self.rebase_comment_char(&[&format!("{onto}..HEAD")]);
        self.integrate(with_comment_char(args, comment))
    }

    /// When `onto` was rewritten since the current branch started from it
    /// (a force push, say): where the branch really started, and the
    /// commits it would otherwise replay that `onto` no longer has, by
    /// summary, oldest first. Read from `onto`'s reflog, as `git merge-base
    /// --fork-point` does, so a fresh clone or an expired reflog finds
    /// nothing. `None` when nothing was rewritten.
    ///
    /// # Errors
    /// When Git fails listing the commits; a revision Git can't find a
    /// fork point or merge base for gives `None`.
    pub fn upstream_rewrite(&self, onto: &str) -> Result<Option<UpstreamRewrite>> {
        if onto.starts_with('-') {
            return Err(Error::Refused(format!("{onto} isn't a branch or commit.")));
        }
        let git = self.git();
        let read = |args: &[&str]| -> Result<Option<String>> {
            let output = git.run_unchecked(&git.command(args).cwd(self.root()))?;
            Ok(output
                .status
                .success()
                .then(|| output.stdout_lossy().trim().to_owned())
                .filter(|oid| !oid.is_empty()))
        };
        let Some(fork_point) = read(&["merge-base", "--fork-point", onto, "HEAD"])? else {
            return Ok(None);
        };
        let Some(base) = read(&["merge-base", onto, "HEAD"])? else {
            return Ok(None);
        };
        if fork_point == base {
            return Ok(None);
        }
        let listed = git.run(
            &git.command([
                "log",
                "--no-show-signature",
                "--reverse",
                "--format=%s",
                &format!("{base}..{fork_point}"),
                "--",
            ])
            .cwd(self.root()),
        )?;
        let left_out: Vec<String> = listed.stdout_lossy().lines().map(str::to_owned).collect();
        if left_out.is_empty() {
            return Ok(None);
        }
        // A rewrite (a rebase, an amend of the content) keeps each
        // commit's author, author date and summary; commits
        // that were only taken away (committed there by mistake, a reset
        // fast-forward, a push someone else overwrote) have no such copy.
        let stamps = |range: String| -> Result<HashMap<String, usize>> {
            let output = git.run(
                &git.command([
                    "log",
                    "--no-show-signature",
                    "--no-merges",
                    "--format=%an%x00%ae%x00%at%x00%s",
                    &range,
                    "--",
                ])
                .cwd(self.root()),
            )?;
            let mut counted = HashMap::new();
            for stamp in output.stdout_lossy().lines() {
                *counted.entry(stamp.to_owned()).or_insert(0) += 1;
            }
            Ok(counted)
        };
        let old = stamps(format!("{base}..{fork_point}"))?;
        let new = stamps(format!("{base}..{onto}"))?;
        let rewritten = !old.is_empty()
            && old
                .iter()
                .all(|(stamp, n)| new.get(stamp).is_some_and(|m| m >= n));
        // Leaving them out of a branch with nothing after them would leave
        // it with no commits of its own: only for a real rewrite.
        if !rewritten && read(&["rev-parse", "HEAD"])?.as_deref() == Some(fork_point.as_str()) {
            return Ok(None);
        }
        Ok(Some(UpstreamRewrite {
            fork_point,
            left_out,
            rewritten,
        }))
    }

    /// [`Self::rebase_keeping_merges`] for a branch whose base `onto` was
    /// rewritten: only the commits after `fork_point` (from
    /// [`Self::upstream_rewrite`]) move onto `onto`, leaving out the old
    /// copies of commits `onto` rewrote.
    ///
    /// # Errors
    /// When `fork_point` isn't on the current branch, or Git fails.
    pub fn rebase_from_fork_point(
        &self,
        onto: &str,
        fork_point: &str,
        keep_merges: bool,
    ) -> Result<Integration> {
        if onto.starts_with('-') || fork_point.starts_with('-') {
            return Err(Error::Refused(format!("{onto} isn't a branch or commit.")));
        }
        if !self.is_ancestor(fork_point, "HEAD") {
            return Err(Error::Refused(
                "Where this branch started isn't on it any more.".to_owned(),
            ));
        }
        // Merges are kept only when they still make sense counted from
        // where the branch really started: one that caught up with the old
        // base would bring its old commits back.
        let keep_merges = keep_merges && self.branch_merges(fork_point)?.keep_by_default();
        let mut args: Vec<OsString> = if keep_merges {
            vec!["rebase".into(), "--rebase-merges=no-rebase-cousins".into()]
        } else {
            vec![
                "-c".into(),
                "rebase.rebaseMerges=false".into(),
                "rebase".into(),
            ]
        };
        args.extend(["--onto".into(), onto.into(), fork_point.into()]);
        let comment = self.rebase_comment_char(&[&format!("{fork_point}..HEAD")]);
        self.integrate(with_comment_char(args, comment))
    }

    /// The merges among the current branch's own commits, the ones a rebase
    /// onto `onto` replays.
    pub fn branch_merges(&self, onto: &str) -> Result<BranchMerges> {
        if onto.starts_with('-') {
            return Err(Error::Refused(format!("{onto} isn't a branch or commit.")));
        }
        let git = self.git();
        let run = |args: &[&str]| git.run(&git.command(args).cwd(self.root()));
        let output = run(&["rev-list", "--parents", &format!("{onto}..HEAD"), "--"])?;
        let text = output.stdout_lossy();
        let commits: HashMap<&str, Vec<&str>> = text
            .lines()
            .filter_map(|line| {
                let mut oids = line.split_whitespace();
                Some((oids.next()?, oids.collect()))
            })
            .collect();
        // A parent outside the range is one `onto` already has.
        let mut merges = BranchMerges::default();
        let mut pulled_from = None;
        for parents in commits.values().filter(|parents| parents.len() > 1) {
            let others = &parents[1..];
            if others.iter().all(|parent| !commits.contains_key(parent)) {
                merges.catching_up += 1;
                continue;
            }
            // Merging the branch's own copy on the remote, as a pull does,
            // is catching up too.
            let upstream = pulled_from.get_or_insert_with(|| {
                run(&["rev-parse", "-q", "--verify", "@{upstream}"])
                    .ok()
                    .map(|output| output.stdout_lossy().trim().to_owned())
            });
            let pulled = upstream.as_deref().is_some_and(|upstream| {
                others
                    .iter()
                    .all(|parent| run(&["merge-base", "--is-ancestor", parent, upstream]).is_ok())
            });
            if pulled {
                merges.catching_up += 1;
            } else {
                merges.branches += 1;
            }
        }
        // Keeping merges leaves the branch on its old base unless its
        // first-parent line starts right where the branch forked from
        // `onto`, as when it merged a branch newer than its own base.
        if merges.branches > 0 {
            let head = run(&["rev-parse", "HEAD"])?
                .stdout_lossy()
                .trim()
                .to_owned();
            let mut tip = head.as_str();
            while let Some(first) = commits.get(tip).and_then(|parents| parents.first()) {
                if !commits.contains_key(first) {
                    break;
                }
                tip = first;
            }
            let root = commits
                .get(tip)
                .and_then(|parents| parents.first())
                .copied();
            let fork = run(&["merge-base", onto, "HEAD"])
                .map(|output| output.stdout_lossy().trim().to_owned())
                .ok();
            merges.from_fork_point = root.is_some() && root == fork.as_deref();
        }
        Ok(merges)
    }

    /// Moves `first` and the commits after it on the current branch onto
    /// `onto`, leaving behind what came before `first`: for a branch
    /// started from the wrong place, or one whose base was squash-merged.
    /// Uncommitted changes are stashed and put back.
    ///
    /// # Errors
    /// When `first` is the first commit, isn't on the current branch, is a
    /// merge or has a merge after it, or Git fails.
    pub fn move_commits_onto(&self, first: &str, onto: &str) -> Result<Integration> {
        let parent = self.linear_parent(first, "moved")?;
        self.integrate(vec![
            "rebase".into(),
            "--autostash".into(),
            "--onto".into(),
            onto.into(),
            parent.into(),
        ])
    }

    /// Signs `first` and the commits after it on the current branch with
    /// the signing key Git is set up with, recreating them. Uncommitted
    /// changes are stashed and put back.
    ///
    /// # Errors
    /// As [`Repository::move_commits_onto`], or when Git can't sign.
    pub fn sign_commits_from(&self, first: &str) -> Result<Integration> {
        if self.in_progress().is_some() {
            return Err(Error::Refused(
                "Finish or abort the operation in progress first.".to_owned(),
            ));
        }
        let parent = self.linear_parent(first, "signed")?;
        // Sign once before anything moves, so a missing key or a signer
        // that can't ask for a passphrase fails here. The probe commit is
        // left dangling.
        let probe = self.git().run(
            &self
                .git()
                .command([
                    "commit-tree",
                    "-S",
                    "-p",
                    "HEAD",
                    "-m",
                    "probe",
                    "HEAD^{tree}",
                ])
                .cwd(self.root()),
        );
        if let Err(error) = probe {
            return Err(Error::Refused(format!("Git couldn't sign: {error}")));
        }
        let mut args: Vec<OsString> = vec![
            "rebase".into(),
            "--autostash".into(),
            "--force-rebase".into(),
            "--gpg-sign".into(),
        ];
        if self.git().version() >= UPDATE_REFS_SINCE {
            args.push("--update-refs".into());
        }
        args.push(parent.into());
        let result = self.integrate(args);
        // Re-signing onto the same parent can't conflict, so any stop is a
        // signing failure: put everything back as it was.
        let stopped = matches!(
            result,
            Ok(Integration::Conflicts) | Err(Error::Failed { .. })
        );
        if stopped && self.in_progress() == Some(crate::InProgress::Rebase) {
            let _ = self
                .git()
                .run(&self.git().command(["rebase", "--abort"]).cwd(self.root()));
            if let Err(error) = result {
                return Err(Error::Refused(format!("Git couldn't sign: {error}")));
            }
            return Err(Error::Refused("Git couldn't sign every commit.".to_owned()));
        }
        result
    }

    /// Adds a `Signed-off-by` trailer with your identity to `first` and
    /// the commits after it on the current branch, as projects that ask
    /// for a Developer Certificate of Origin need, recreating them. One
    /// whose last trailer is already yours keeps just that one.
    /// Uncommitted changes are stashed and put back; branches stacked on
    /// these commits move with them on Git 2.38 and later.
    ///
    /// # Errors
    /// As [`Repository::move_commits_onto`].
    pub fn sign_off_commits_from(&self, first: &str) -> Result<Integration> {
        if self.in_progress().is_some() {
            return Err(Error::Refused(
                "Finish or abort the operation in progress first.".to_owned(),
            ));
        }
        let parent = self.linear_parent(first, "signed off")?;
        let mut args: Vec<OsString> = vec![
            "rebase".into(),
            "--autostash".into(),
            "--force-rebase".into(),
            "--signoff".into(),
        ];
        if self.git().version() >= UPDATE_REFS_SINCE {
            args.push("--update-refs".into());
        }
        args.push(parent.into());
        let result = self.integrate(args);
        // On the same parent nothing conflicts, so a stop is a signer or
        // hook failing: put everything back as it was.
        let stopped = matches!(
            result,
            Ok(Integration::Conflicts) | Err(Error::Failed { .. })
        );
        if stopped && self.in_progress() == Some(InProgress::Rebase) {
            let _ = self
                .git()
                .run(&self.git().command(["rebase", "--abort"]).cwd(self.root()));
            return Err(Error::Refused(match result {
                Err(error) => format!("Git couldn't sign off every commit: {error}"),
                _ => "Git couldn't sign off every commit.".to_owned(),
            }));
        }
        result
    }

    /// The parent of `first`, a commit on the current branch's own line
    /// with no merge from it up to HEAD, so a rebase from that parent
    /// replays exactly `first` and the commits after it. `verb` finishes
    /// "The first commit can't be …".
    fn linear_parent(&self, first: &str, verb: &str) -> Result<String> {
        let run = |args: &[&str]| self.git().run(&self.git().command(args).cwd(self.root()));
        let first = run(&["rev-parse", "--verify", &format!("{first}^{{commit}}")])?
            .stdout_lossy()
            .trim()
            .to_owned();
        if run(&["merge-base", "--is-ancestor", &first, "HEAD"]).is_err() {
            return Err(Error::Refused(
                "That commit isn't on the current branch.".to_owned(),
            ));
        }
        let Ok(parent) = run(&["rev-parse", "--verify", "-q", &format!("{first}^")]) else {
            return Err(Error::Refused(format!("The first commit can't be {verb}.")));
        };
        let parent = parent.stdout_lossy().trim().to_owned();
        let merges = run(&["rev-list", "--merges", &format!("{parent}..HEAD")])?;
        if !merges.stdout.is_empty() {
            return Err(Error::Refused(format!(
                "Commits with a merge among them can't be {verb}."
            )));
        }
        Ok(parent)
    }

    /// Applies these commits, oldest first, on the current branch. One
    /// whose change the branch already has, so it would be empty, is
    /// skipped rather than stopping the rest; one that was empty to begin
    /// with is kept.
    pub fn cherry_pick(&self, commits: &[&str]) -> Result<Integration> {
        self.cherry_pick_with(commits, CherryPick::default())
    }

    /// Applies these commits, oldest first, on the current branch, as
    /// `options` say. A merge among them brings in what it merged, measured
    /// from its first parent.
    pub fn cherry_pick_with(&self, commits: &[&str], options: CherryPick) -> Result<Integration> {
        let args = |commits: &[&str]| {
            let mut args: Vec<OsString> = vec!["cherry-pick".into()];
            if options.mainline {
                args.extend(["-m".into(), "1".into()]);
            }
            if options.record_origin {
                args.push("-x".into());
            }
            if options.no_commit {
                args.push("--no-commit".into());
            } else {
                // A commit made empty on purpose (such as to run CI) comes
                // along; one that becomes empty here still stops, and the
                // loop below skips it.
                args.push("--allow-empty".into());
            }
            args.extend(commits.iter().map(OsString::from));
            args
        };
        if !options.no_commit {
            let mut result = self.integrate(args(commits));
            // Git before 2.45 has no --empty=drop: it stops on a pick that
            // became empty, with nothing unmerged and nothing staged.
            while matches!(result, Err(Error::Failed { .. }))
                && self.in_progress() == Some(InProgress::CherryPick)
                && !self.has_conflicts()?
                && self
                    .git()
                    .run(
                        &self
                            .git()
                            .command(["diff", "--cached", "--quiet"])
                            .cwd(self.root()),
                    )
                    .is_ok()
            {
                result = self.integrate(vec!["cherry-pick".into(), "--skip".into()]);
            }
            return result;
        }
        self.apply_without_committing(commits, args)
    }

    /// Applies `commits` one at a time with `--no-commit`, so a conflict
    /// stops with no cherry-pick left in progress, and the changes stay
    /// apart from anything staged before.
    fn apply_without_committing(
        &self,
        commits: &[&str],
        args: impl Fn(&[&str]) -> Vec<OsString>,
    ) -> Result<Integration> {
        if self.has_conflicts()? {
            return Err(Error::Refused(
                "Resolve the conflicts in Changes first.".to_owned(),
            ));
        }
        let staged = self.git().run_unchecked(
            &self
                .git()
                .command(["diff", "--cached", "--quiet"])
                .cwd(self.root()),
        )?;
        if !staged.status.success() {
            return Err(Error::Refused(
                "Commit or unstage what's staged first, so the applied changes stay separate."
                    .to_owned(),
            ));
        }
        for (done, commit) in commits.iter().enumerate() {
            match self.integrate(args(&[commit])) {
                Ok(_) => {}
                Err(Error::Failed { .. }) if self.has_conflicts()? => {
                    let left = commits.len() - done - 1;
                    if left == 0 {
                        return Ok(Integration::Conflicts);
                    }
                    return Err(Error::Refused(format!(
                        "{commit:.7} conflicted, so it and the {left} commit{} after it weren't applied. \
                         Resolve the conflicts in Changes.",
                        if left == 1 { "" } else { "s" },
                    )));
                }
                Err(error) => return Err(error),
            }
        }
        let applied = self.git().run_unchecked(
            &self
                .git()
                .command(["diff", "--cached", "--quiet"])
                .cwd(self.root()),
        )?;
        if applied.status.success() {
            return Err(Error::Refused(
                "This branch already has those changes, so nothing was applied.".to_owned(),
            ));
        }
        if commits.len() > 1 {
            // Git leaves only the last commit's message; it would mislabel
            // the combined changes.
            let _ = std::fs::remove_file(self.git_dir().join("MERGE_MSG"));
        }
        Ok(Integration::Completed)
    }

    /// Creates a commit that undoes `commit`.
    pub fn revert(&self, commit: &str) -> Result<Integration> {
        self.integrate(vec!["revert".into(), "--no-edit".into(), commit.into()])
    }

    /// Creates a commit that undoes merge commit `commit`: the changes it
    /// brought in, measured from its first parent, the branch merged into.
    pub fn revert_merge(&self, commit: &str) -> Result<Integration> {
        self.integrate(vec![
            "revert".into(),
            "--no-edit".into(),
            "-m".into(),
            "1".into(),
            commit.into(),
        ])
    }

    /// Applies the changes merge commit `commit` brought in, measured from
    /// its first parent, as one commit on the current branch.
    pub fn cherry_pick_merge(&self, commit: &str) -> Result<Integration> {
        self.cherry_pick_with(
            &[commit],
            CherryPick {
                mainline: true,
                ..CherryPick::default()
            },
        )
    }

    /// Creates a commit undoing each of `commits`, in the order given:
    /// newest first, so each revert applies cleanly on top of the last.
    pub fn revert_commits(&self, commits: &[&str]) -> Result<Integration> {
        let mut args: Vec<OsString> = vec!["revert".into(), "--no-edit".into()];
        args.extend(commits.iter().map(OsString::from));
        self.integrate(args)
    }

    /// Moves the current branch to `revision`.
    pub fn reset(&self, revision: &str, mode: ResetMode) -> Result<()> {
        let mode = match mode {
            ResetMode::Soft => "--soft",
            ResetMode::Mixed => "--mixed",
            ResetMode::Hard => "--hard",
        };
        self.git().run(
            &self
                .git()
                .command(["reset", "-q", mode, revision])
                .cwd(self.root()),
        )?;
        Ok(())
    }

    /// Continues, skips or aborts the operation in progress.
    pub fn resolve_operation(&self, action: OperationAction) -> Result<Integration> {
        let Some(operation) = self.in_progress() else {
            return Ok(Integration::Completed);
        };
        let command = match operation {
            InProgress::Merge => "merge",
            InProgress::Rebase => "rebase",
            InProgress::ApplyMailbox => "am",
            InProgress::CherryPick => "cherry-pick",
            InProgress::Revert => "revert",
            InProgress::Bisect => {
                self.git()
                    .run(&self.git().command(["bisect", "reset"]).cwd(self.root()))?;
                return Ok(Integration::Completed);
            }
        };
        let flag = match action {
            OperationAction::Continue => "--continue",
            OperationAction::Skip => "--skip",
            OperationAction::Abort => "--abort",
        };
        // Message lines that start with the comment character, such as
        // `#123 Fix login`, stay in the commit this makes.
        let comment = match action {
            OperationAction::Continue => self.continue_comment_char(operation),
            OperationAction::Skip if operation == InProgress::Rebase => {
                self.continue_comment_char(operation)
            }
            _ => None,
        };
        if action == OperationAction::Abort {
            // Git refuses over edits it would lose, with the conflicts still
            // there: that isn't an abort that stopped.
            let mut args = vec![command, flag];
            if matches!(operation, InProgress::Rebase | InProgress::ApplyMailbox) {
                // A hard reset that reached into submodules would discard
                // the edits there.
                args.splice(0..0, ["-c", "submodule.recurse=false"]);
            }
            self.git().run(&self.git().command(args).cwd(self.root()))?;
            return Ok(Integration::Completed);
        }
        let result = self.integrate(with_comment_char(
            vec![command.into(), flag.into()],
            comment,
        ));
        match result {
            // Continuing a sequence can stop at the next conflict.
            Ok(Integration::Completed) if self.in_progress().is_some() => {
                Ok(Integration::Conflicts)
            }
            other => other,
        }
    }

    /// Resolves conflicted paths with one side's version and marks them
    /// resolved. A path the side deleted is removed.
    pub fn resolve_with(&self, paths: &[PathBuf], side: Side) -> Result<()> {
        self.resolve_with_notes(paths, side).map(|_| ())
    }

    /// [`Self::resolve_with`], with a line for each submodule whose
    /// checkout or folder was left as it was, to tell the person.
    ///
    /// # Errors
    /// When Git fails resolving a path.
    pub fn resolve_with_notes(&self, paths: &[PathBuf], side: Side) -> Result<Vec<String>> {
        let mut notes = Vec::new();
        for path in paths {
            // `checkout --ours` leaves a submodule as it is, and adding it
            // then records whatever its checkout is on.
            let stage = if side == Side::Ours { 2 } else { 3 };
            if let Some(commit) = self.submodule_side(path, stage)? {
                let checkout = self.resolve_submodule(path, &commit)?;
                notes.extend(checkout.note(path, &commit));
                continue;
            }
            // That side deleted a submodule: `git rm` would delete its
            // folder unchecked.
            if self.submodule_conflict(path)?.is_some() {
                let folder = self.remove_conflicted_submodule(path)?;
                notes.extend(folder.note(path));
                continue;
            }
            let checkout = self.git().run_unchecked(
                &self
                    .git()
                    .command([
                        // Names as they are, not patterns.
                        OsString::from("--literal-pathspecs"),
                        "checkout".into(),
                        side.flag().into(),
                        "--".into(),
                        path.as_os_str().to_owned(),
                    ])
                    .cwd(self.root()),
            )?;
            let args: Vec<OsString> = if checkout.status.success() {
                vec![
                    "--literal-pathspecs".into(),
                    "add".into(),
                    "--".into(),
                    path.as_os_str().to_owned(),
                ]
            } else {
                vec![
                    "--literal-pathspecs".into(),
                    "rm".into(),
                    "-q".into(),
                    "--".into(),
                    path.as_os_str().to_owned(),
                ]
            };
            self.git().run(&self.git().command(args).cwd(self.root()))?;
        }
        Ok(notes)
    }

    /// Paths whose conflict in the step now stopped was marked resolved:
    /// Git keeps their conflicted versions (resolve-undo), so
    /// [`Self::resolve_again`] can bring them back. A record left from an
    /// earlier step, already committed, isn't listed: its "ours" no longer
    /// matches HEAD.
    ///
    /// # Errors
    /// When Git can't read the index or HEAD.
    pub fn resolved_conflicts(&self) -> Result<Vec<PathBuf>> {
        let records = self.resolve_undo()?;
        if records.is_empty() {
            return Ok(Vec::new());
        }
        let mut args: Vec<OsString> = vec![
            "--literal-pathspecs".into(),
            "ls-files".into(),
            "-s".into(),
            "-z".into(),
            "--".into(),
        ];
        args.extend(records.iter().map(|(path, _)| path.as_os_str().to_owned()));
        let index = self.git().run(&self.git().command(args).cwd(self.root()))?;
        let index = parse_stage_lines(&index.stdout);
        let mut args: Vec<OsString> = vec![
            "--literal-pathspecs".into(),
            "ls-tree".into(),
            "-z".into(),
            "HEAD".into(),
            "--".into(),
        ];
        args.extend(records.iter().map(|(path, _)| path.as_os_str().to_owned()));
        let head = self
            .git()
            .run_unchecked(&self.git().command(args).cwd(self.root()))?;
        // `<mode> <type> <oid>\t<path>`
        let head: Vec<(PathBuf, String)> = head
            .stdout
            .split(|b| *b == 0)
            .filter_map(|entry| {
                let tab = entry.iter().position(|b| *b == b'\t')?;
                let oid = String::from_utf8_lossy(&entry[..tab])
                    .split(' ')
                    .nth(2)?
                    .to_owned();
                Some((crate::path::path_from_bytes(&entry[tab + 1..]), oid))
            })
            .collect();
        Ok(records
            .into_iter()
            .filter(|(path, stages)| {
                // Still marked resolved, not in conflict again.
                let resolved = index
                    .iter()
                    .filter(|entry| entry.path == *path)
                    .all(|entry| entry.stage == 0);
                let ours = stages
                    .iter()
                    .find(|entry| entry.stage == 2)
                    .map(|entry| entry.oid.as_str());
                let at_head = head
                    .iter()
                    .find(|(p, _)| p == path)
                    .map(|(_, oid)| oid.as_str());
                resolved && ours == at_head
            })
            .map(|(path, _)| path)
            .collect())
    }

    /// Git's resolve-undo records: each path's conflicted index entries.
    fn resolve_undo(&self) -> Result<Vec<(PathBuf, Vec<StageEntry>)>> {
        let output = self.git().run(
            &self
                .git()
                .command(["ls-files", "--resolve-undo", "-z"])
                .cwd(self.root()),
        )?;
        let mut records: Vec<(PathBuf, Vec<StageEntry>)> = Vec::new();
        for entry in parse_stage_lines(&output.stdout) {
            match records.last_mut() {
                Some((path, stages)) if *path == entry.path => stages.push(entry),
                _ => records.push((entry.path.clone(), vec![entry])),
            }
        }
        Ok(records)
    }

    /// Puts the conflict back in paths marked resolved, from Git's record
    /// of it: the index holds the conflicted versions again, and a text file
    /// gets its conflict markers back (its resolution in the work tree is
    /// replaced). A resolution `rerere` remembered is forgotten, or it would
    /// fill the file in again next time. A conflict without both sides,
    /// such as a file one side deleted, keeps the file as it is.
    ///
    /// # Errors
    /// When Git has no record of the conflict, or fails.
    pub fn resolve_again(&self, paths: &[PathBuf]) -> Result<()> {
        let records = self.resolve_undo()?;
        let mut info = Vec::new();
        let mut text = Vec::new();
        for path in paths {
            let Some((_, stages)) = records.iter().find(|(p, _)| p == path) else {
                return Err(Error::Refused(format!(
                    "Git no longer has the conflict in {} to bring back.",
                    path.display()
                )));
            };
            let bytes = path.as_os_str().as_encoded_bytes();
            // Out goes the resolved entry, in come the conflicted ones.
            info.extend_from_slice(b"0 0000000000000000000000000000000000000000\t");
            info.extend_from_slice(bytes);
            info.push(0);
            for entry in stages {
                info.extend_from_slice(
                    format!("{} {} {}\t", entry.mode, entry.oid, entry.stage).as_bytes(),
                );
                info.extend_from_slice(bytes);
                info.push(0);
            }
            let has = |stage| stages.iter().any(|entry| entry.stage == stage);
            if has(2) && has(3) && stages.iter().all(|entry| entry.mode.starts_with("100")) {
                text.push(path.clone());
            }
        }
        self.git().run(
            &self
                .git()
                .command(["update-index", "-z", "--index-info"])
                .stdin(info)
                .cwd(self.root()),
        )?;
        let command = |args: &[&str], path: &Path| {
            let mut all: Vec<OsString> = vec!["--literal-pathspecs".into()];
            all.extend(args.iter().map(OsString::from));
            all.push("--".into());
            all.push(path.as_os_str().to_owned());
            self.git().command(all).cwd(self.root())
        };
        for path in &text {
            // Fails harmlessly when rerere is off or remembers nothing.
            let _ = self
                .git()
                .run_unchecked(&command(&["rerere", "forget"], path));
            self.git().run(&command(&["checkout", "--merge"], path))?;
        }
        Ok(())
    }

    /// Marks conflicted paths resolved as they are in the work tree.
    pub fn mark_resolved(&self, paths: &[PathBuf]) -> Result<()> {
        self.stage(paths)
    }
}

/// The merges on a branch that a rebase replays: see
/// [`Repository::branch_merges`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BranchMerges {
    /// Merges of work that isn't in the new base yet, like a sub-branch
    /// merged into the branch. Flattening them loses that shape.
    pub branches: usize,
    /// Merges that only caught up with commits the new base already has,
    /// like merging main into the branch. A rebase drops these.
    pub catching_up: usize,
    /// Whether the branch's own line of commits starts where it forked
    /// from the new base, so keeping merges still moves all of it.
    pub from_fork_point: bool,
}

/// What [`Repository::upstream_rewrite`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstreamRewrite {
    /// Where the branch started from the base, before it was rewritten.
    pub fork_point: String,
    /// The old commits of the base the branch still has, by summary,
    /// oldest first: a plain rebase would replay them as its own.
    pub left_out: Vec<String>,
    /// Whether the base has a new copy of each of them (same author,
    /// author date and summary), so they were rewritten rather than taken away. When
    /// not, they may be the branch's own work.
    pub rewritten: bool,
}

impl BranchMerges {
    /// Keep merges when there are some worth keeping and none that would
    /// pull the old base back in: with `--rebase-merges`, a merge of main
    /// into the branch keeps the branch's commits on the old base.
    #[must_use]
    pub fn keep_by_default(self) -> bool {
        self.branches > 0 && self.catching_up == 0 && self.from_fork_point
    }
}

/// One `<mode> <oid> <stage>\t<path>` line of `ls-files -s` or
/// `--resolve-undo`.
#[derive(Clone, Debug)]
struct StageEntry {
    path: PathBuf,
    mode: String,
    oid: String,
    stage: u8,
}

fn parse_stage_lines(bytes: &[u8]) -> Vec<StageEntry> {
    bytes
        .split(|b| *b == 0)
        .filter_map(|entry| {
            let tab = entry.iter().position(|b| *b == b'\t')?;
            let head = String::from_utf8_lossy(&entry[..tab]).into_owned();
            let mut fields = head.split(' ');
            let mode = fields.next()?.to_owned();
            let oid = fields.next()?.to_owned();
            let stage = fields.next()?.parse().ok()?;
            Some(StageEntry {
                path: crate::path::path_from_bytes(&entry[tab + 1..]),
                mode,
                oid,
                stage,
            })
        })
        .collect()
}

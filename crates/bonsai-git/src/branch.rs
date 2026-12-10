//! Creating, renaming, deleting and switching branches, and managing tags.

use std::{ffi::OsString, path::PathBuf};

use crate::{Error, Repository, Result, scratch_objects::ScratchObjects};

/// The first Git whose `merge-tree` can merge without a work tree.
const MERGE_TREE_SINCE: crate::GitVersion = crate::GitVersion::new(2, 38, 0);

/// Why a branch looks ready to delete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaleReason {
    /// Every commit on it is in the base branch.
    Merged,
    /// Its commits aren't in the base branch, but what they change is,
    /// as after a squash merge or a rebase merge of its pull request:
    /// merging it would change nothing.
    ChangesInBase,
    /// A commit in the base branch makes the same change as the whole
    /// branch, but the base has changed the same lines since, so that
    /// can't be confirmed; check before deleting.
    PatchInBase,
    /// Its upstream branch was deleted on the remote, usually after its pull
    /// request merged; its commits may not be in the base branch.
    UpstreamGone,
}

/// A local branch that looks ready to delete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaleBranch {
    pub name: String,
    pub reason: StaleReason,
    /// Where its work is, such as `main` or `origin/main`.
    pub into: Option<String>,
}

/// A branch work lands in: the base branch or its upstream.
struct LandingTarget {
    full: String,
    short: String,
    /// Its tree, which merging an already-landed branch leaves as it is.
    tree: String,
}

/// Whether `name` is a valid branch or tag name under Git's ref rules
/// (`git check-ref-format`), so dialogs can validate as the user types.
#[must_use]
pub fn is_valid_ref_name(name: &str) -> bool {
    if name.is_empty()
        || name == "@"
        || name.starts_with('-')
        || name.ends_with('/')
        || name.ends_with('.')
        || name.contains("..")
        || name.contains("@{")
        || name.contains("//")
    {
        return false;
    }
    if name
        .chars()
        .any(|c| c.is_ascii_control() || " ~^:?*[\\".contains(c))
    {
        return false;
    }
    name.split('/').all(|component| {
        // Git's `.lock` rule is case-sensitive.
        !component.is_empty()
            && !component.starts_with('.')
            && component
                .rsplit_once('.')
                .is_none_or(|(_, ext)| ext != "lock")
    })
}

/// What stopped a branch switch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckoutBlocker {
    /// Uncommitted changes to these files would be overwritten.
    LocalChanges(Vec<PathBuf>),
    /// These untracked files would be overwritten.
    UntrackedFiles(Vec<PathBuf>),
}

impl CheckoutBlocker {
    #[must_use]
    pub fn paths(&self) -> &[PathBuf] {
        match self {
            Self::LocalChanges(paths) | Self::UntrackedFiles(paths) => paths,
        }
    }
}

fn failed_stderr(error: &Error) -> Option<&str> {
    match error {
        Error::Failed { record } => Some(&record.stderr),
        _ => None,
    }
}

impl Error {
    /// A branch delete refused because the branch is not merged.
    #[must_use]
    pub fn is_not_fully_merged(&self) -> bool {
        failed_stderr(self).is_some_and(|stderr| stderr.contains("is not fully merged"))
    }

    /// A switch refused because it would overwrite files.
    #[must_use]
    pub fn checkout_blocker(&self) -> Option<CheckoutBlocker> {
        let stderr = failed_stderr(self)?;
        let untracked = stderr.contains("untracked working tree files would be");
        if !untracked && !stderr.contains("Your local changes to the following files would be") {
            return None;
        }
        let paths: Vec<PathBuf> = stderr
            .lines()
            .filter_map(|line| line.strip_prefix('\t'))
            .map(|path| PathBuf::from(path.trim()))
            .collect();
        Some(if untracked {
            CheckoutBlocker::UntrackedFiles(paths)
        } else {
            CheckoutBlocker::LocalChanges(paths)
        })
    }
}

impl Repository {
    fn run_args<I, S>(&self, args: I) -> Result<()>
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.git().run(&self.git().command(args).cwd(self.root()))?;
        Ok(())
    }

    /// Creates `name` at `start` (any revision; HEAD when `None`), and
    /// switches to it when `checkout` is set.
    pub fn create_branch(&self, name: &str, start: Option<&str>, checkout: bool) -> Result<()> {
        let mut args = if checkout {
            vec!["switch", "--no-track", "-c", name]
        } else {
            vec!["branch", "--no-track", "--", name]
        };
        args.extend(start);
        self.run_args(args)
    }

    /// Switches to a new branch `name` with no history: its first commit
    /// will have no parents, and the branch exists once that's made. With
    /// `keep_files`, HEAD's files are staged, ready to be that first
    /// commit, and uncommitted changes stay as they are. Without it the
    /// branch starts with nothing tracked, and Git refuses while tracked
    /// files have changes it would lose. Untracked files stay either way.
    ///
    /// # Errors
    /// When a merge, rebase, bisect or the like is in progress, the branch
    /// exists, or Git refuses to switch.
    pub fn create_orphan_branch(&self, name: &str, keep_files: bool) -> Result<()> {
        if self.in_progress().is_some() {
            return Err(Error::Refused(
                "Finish or stop the merge, rebase or bisect in progress first.".to_owned(),
            ));
        }
        if keep_files {
            self.run_args(["checkout", "-q", "--orphan", name])
        } else {
            self.run_args(["switch", "-q", "--orphan", name])
        }
    }

    /// Moves the local branch `name` forward to its upstream, without
    /// switching to it or touching any file. Refuses when the branch has
    /// commits its upstream doesn't, or is checked out, rebased or bisected
    /// in any worktree.
    ///
    /// # Errors
    /// When it has no upstream, can't fast-forward, or is in use.
    pub fn fast_forward_branch(&self, name: &str) -> Result<()> {
        let git = self.git();
        let read = |args: &[&str]| -> Result<String> {
            Ok(git
                .run(&git.command(args.iter().copied()).cwd(self.root()))?
                .stdout_lossy()
                .trim()
                .to_owned())
        };
        let branch = format!("refs/heads/{name}");
        // What the sidebar shows as its upstream, read without parsing the
        // name as a revision.
        let upstream = read(&["for-each-ref", "--format=%(upstream)", &branch])?;
        if upstream.is_empty() {
            return Err(Error::Refused(format!(
                "{name} doesn't track another branch."
            )));
        }
        let short = short_ref(&upstream);
        if let Some(place) = self.branch_in_use(&branch)? {
            return Err(Error::Refused(format!(
                "{name} is {place}. Bring it up to date there instead."
            )));
        }
        let old = read(&["rev-parse", "--verify", &format!("{branch}^{{commit}}")])?;
        let new = read(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{upstream}^{{commit}}"),
        ])
        .ok()
        .filter(|oid| !oid.is_empty())
        .ok_or_else(|| {
            Error::Refused(format!(
                "{short} isn't here. Fetch, or have {name} track another branch."
            ))
        })?;
        if old == new {
            return Err(Error::Refused(format!(
                "{name} is already up to date with {short}."
            )));
        }
        let ancestor = git.run_unchecked(
            &git.command(["merge-base", "--is-ancestor", &old, &new])
                .cwd(self.root()),
        )?;
        if !ancestor.status.success() {
            return Err(Error::Refused(format!(
                "{name} has commits that {short} doesn't, so it can't just move forward. Switch to it and pull to merge or rebase."
            )));
        }
        // Only if it hasn't moved since it was read.
        git.run(
            &git.command([
                "update-ref",
                "-m",
                &format!("bonsai: fast-forward to {short}"),
                &branch,
                &new,
                &old,
            ])
            .cwd(self.root()),
        )?;
        Ok(())
    }

    /// Where `branch` (a full ref) is in use, as a phrase: checked out,
    /// or being rebased or bisected, in this or another worktree. Git
    /// shows such a worktree as detached, so its state files are read.
    pub(crate) fn branch_in_use(&self, branch: &str) -> Result<Option<String>> {
        let git = self.git();
        let list = git
            .run(
                &git.command(["worktree", "list", "--porcelain"])
                    .cwd(self.root()),
            )?
            .stdout_lossy();
        let mut path = String::new();
        for line in list.lines() {
            if let Some(found) = line.strip_prefix("worktree ") {
                found.clone_into(&mut path);
            } else if line.strip_prefix("branch ") == Some(branch) {
                return Ok(Some(format!("checked out in {path}")));
            }
        }
        let common = git
            .run(
                &git.command(["rev-parse", "--path-format=absolute", "--git-common-dir"])
                    .cwd(self.root()),
            )?
            .stdout_lossy()
            .trim()
            .to_owned();
        let common = PathBuf::from(common);
        let mut dirs = vec![common.clone()];
        if let Ok(entries) = std::fs::read_dir(common.join("worktrees")) {
            dirs.extend(entries.flatten().map(|entry| entry.path()));
        }
        let short = branch.strip_prefix("refs/heads/").unwrap_or(branch);
        let read = |path: PathBuf| std::fs::read_to_string(path).unwrap_or_default();
        for dir in dirs {
            for rebase in ["rebase-merge", "rebase-apply"] {
                if read(dir.join(rebase).join("head-name")).trim() == branch
                    || read(dir.join(rebase).join("update-refs"))
                        .lines()
                        .any(|line| line.trim() == branch)
                {
                    return Ok(Some("being rebased".to_owned()));
                }
            }
            if read(dir.join("BISECT_START")).trim() == short {
                return Ok(Some("being bisected".to_owned()));
            }
        }
        Ok(None)
    }

    pub fn rename_branch(&self, old: &str, new: &str) -> Result<()> {
        self.run_args(["branch", "-m", "--", old, new])?;
        // Saved patch series versions go along; losing them loses nothing
        // of the branch.
        let _ = self.move_series(old, new);
        Ok(())
    }

    /// Hides `full_ref` (such as `refs/heads/topic`) from History's graph
    /// of every branch, or shows it again. Kept in the repository's config
    /// as `bonsai.hide`, so it lasts.
    ///
    /// # Errors
    /// When Git can't write the repository's config.
    pub fn set_hidden(&self, full_ref: &str, hidden: bool) -> Result<()> {
        let output = self.git().run_unchecked(
            &self
                .git()
                .command([
                    "config",
                    "--unset-all",
                    "--fixed-value",
                    "bonsai.hide",
                    full_ref,
                ])
                .cwd(self.root()),
        )?;
        // 5: it wasn't hidden.
        if !output.status.success() && output.status.code() != Some(5) {
            return Err(Error::Failed {
                record: Box::new(output.record),
            });
        }
        if hidden {
            self.run_args(["config", "--add", "bonsai.hide", full_ref])?;
        }
        Ok(())
    }

    /// Shows every hidden branch and tag in History again.
    ///
    /// # Errors
    /// When Git can't write the repository's config.
    pub fn show_all_hidden(&self) -> Result<()> {
        let output = self.git().run_unchecked(
            &self
                .git()
                .command(["config", "--unset-all", "bonsai.hide"])
                .cwd(self.root()),
        )?;
        if output.status.success() || output.status.code() == Some(5) {
            Ok(())
        } else {
            Err(Error::Failed {
                record: Box::new(output.record),
            })
        }
    }

    /// Sets what `name` is for (`branch.<name>.description`), or removes
    /// the description when `text` is empty.
    ///
    /// # Errors
    /// When Git can't write the repository's config.
    pub fn set_branch_description(&self, name: &str, text: &str) -> Result<()> {
        let key = format!("branch.{name}.description");
        let text = text.trim();
        if !text.is_empty() {
            return self.run_args(["config", &key, text]);
        }
        let output = self.git().run_unchecked(
            &self
                .git()
                .command(["config", "--unset", &key])
                .cwd(self.root()),
        )?;
        // 5: there was no description.
        if output.status.success() || output.status.code() == Some(5) {
            Ok(())
        } else {
            Err(Error::Failed {
                record: Box::new(output.record),
            })
        }
    }

    /// Deletes a local branch. Without `force`, Git refuses a branch whose
    /// commits are not merged; check [`Error::is_not_fully_merged`].
    pub fn delete_branch(&self, name: &str, force: bool) -> Result<()> {
        self.run_args(["branch", if force { "-D" } else { "-d" }, "--", name])?;
        // A new branch with the name starts its series afresh.
        let _ = self.forget_series(Some(name));
        Ok(())
    }

    /// Local branches that can probably go: those whose commits are all in
    /// `base` or its upstream, those whose changes are (as after a squash
    /// or rebase merge), and those whose upstream was deleted on the
    /// remote. The current branch and `base` itself are left out.
    pub fn stale_branches(&self, base: &str) -> Result<Vec<StaleBranch>> {
        let output = self.git().run(
            &self
                .git()
                .command([
                    "for-each-ref",
                    "--format=%(refname:short)%00%(upstream:track)%00%(HEAD)",
                    "refs/heads",
                ])
                .cwd(self.root()),
        )?;
        let targets = self.landing_targets(base)?;
        let mut merged: Vec<(String, String)> = Vec::new();
        for target in &targets {
            let output = self.git().run(
                &self
                    .git()
                    .command([
                        "branch",
                        "--format=%(refname:short)",
                        "--merged",
                        &target.full,
                    ])
                    .cwd(self.root()),
            )?;
            for name in output.stdout_lossy().lines().map(str::trim) {
                if !merged.iter().any(|(merged, _)| merged == name) {
                    merged.push((name.to_owned(), target.short.clone()));
                }
            }
        }
        // Trial merges write objects; keep them out of the repository.
        let scratch = ScratchObjects::new(self, self.git()).ok();
        let partial = self.is_partial().unwrap_or(true);
        let mut stale = Vec::new();
        for line in output.stdout_lossy().lines() {
            let mut fields = line.split('\0');
            let (Some(name), Some(track), Some(head)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            if name == base || head == "*" {
                continue;
            }
            let found = if let Some((_, into)) = merged.iter().find(|(merged, _)| merged == name) {
                Some((StaleReason::Merged, into.clone()))
            } else {
                targets.iter().find_map(|target| {
                    self.changes_in(target, name, scratch.as_ref(), partial)
                        .ok()
                        .flatten()
                        .map(|reason| (reason, target.short.clone()))
                })
            };
            let (reason, into) = match found {
                Some((reason, into)) => (reason, Some(into)),
                None if track == "[gone]" => (StaleReason::UpstreamGone, None),
                None => continue,
            };
            stale.push(StaleBranch {
                name: name.to_owned(),
                reason,
                into,
            });
        }
        Ok(stale)
    }

    /// `base` and its upstream, where squash merges usually land first,
    /// leaving out one the other already contains.
    fn landing_targets(&self, base: &str) -> Result<Vec<LandingTarget>> {
        let output = self.git().run(
            &self
                .git()
                .command([
                    "for-each-ref",
                    "--format=%(objectname)%00%(upstream)%00%(upstream:short)",
                    &format!("refs/heads/{base}"),
                ])
                .cwd(self.root()),
        )?;
        let text = output.stdout_lossy();
        let mut fields = text.trim_end().split('\0');
        let local_oid = fields.next().unwrap_or_default().to_owned();
        let local = LandingTarget {
            full: format!("refs/heads/{base}"),
            short: base.to_owned(),
            tree: String::new(),
        };
        let upstream = match (fields.next(), fields.next()) {
            (Some(full), Some(short)) if !full.is_empty() => Some(LandingTarget {
                full: full.to_owned(),
                short: short.to_owned(),
                tree: String::new(),
            }),
            _ => None,
        };
        let mut targets = match upstream {
            None => vec![local],
            Some(upstream) => {
                let contains = |ancestor: &str, tip: &str| {
                    self.git()
                        .run_unchecked(
                            &self
                                .git()
                                .command(["merge-base", "--is-ancestor", ancestor, tip])
                                .cwd(self.root()),
                        )
                        .is_ok_and(|output| output.status.success())
                };
                if local_oid.is_empty() || contains(&local_oid, &upstream.full) {
                    vec![upstream]
                } else if contains(&upstream.full, &local.full) {
                    vec![local]
                } else {
                    vec![local, upstream]
                }
            }
        };
        for target in &mut targets {
            let tree = self.git().run(
                &self
                    .git()
                    .command(["rev-parse", &format!("{}^{{tree}}", target.full)])
                    .cwd(self.root()),
            )?;
            tree.stdout_lossy().trim().clone_into(&mut target.tree);
        }
        Ok(targets)
    }

    /// Whether everything branch `name` changes since it left `target`
    /// is already there, as after a squash merge.
    ///
    /// With Git 2.38 or later, a trial merge with `merge-tree` that leaves
    /// the target's tree as it is means merging would change nothing:
    /// [`StaleReason::ChangesInBase`]. Only when that merge conflicts (the
    /// target changed the same lines since), or with older Git, the
    /// branch's whole change, as one patch, is looked for among the
    /// target's commits: [`StaleReason::PatchInBase`], weaker, as patch ids
    /// ignore whitespace and a later revert. Never in a partial clone,
    /// where reading old commits would download them.
    fn changes_in(
        &self,
        target: &LandingTarget,
        name: &str,
        scratch: Option<&ScratchObjects>,
        partial: bool,
    ) -> Result<Option<StaleReason>> {
        let git = self.git();
        let branch = format!("refs/heads/{name}");
        let base_commit = format!("{}^{{commit}}", target.full);
        if git.version() >= MERGE_TREE_SINCE
            && let Some(scratch) = scratch
        {
            let merge = git.run_unchecked(
                &scratch
                    .apply(git.command([
                        "merge-tree",
                        "--write-tree",
                        "--no-messages",
                        &base_commit,
                        &branch,
                    ]))
                    .env("GIT_NO_LAZY_FETCH", "1")
                    .cwd(self.root()),
            )?;
            match merge.status.code() {
                Some(0) => {
                    let tree = merge.stdout_lossy();
                    let tree = tree.lines().next().unwrap_or_default().trim();
                    return Ok((!tree.is_empty() && tree == target.tree)
                        .then_some(StaleReason::ChangesInBase));
                }
                Some(1) => {}
                _ => return Ok(None),
            }
        }
        if partial {
            return Ok(None);
        }
        Ok(self
            .changes_in_by_patch(&base_commit, &branch, scratch)?
            .then_some(StaleReason::PatchInBase))
    }

    /// Whether `base` has a commit with the same patch as all of `branch`
    /// since they forked.
    fn changes_in_by_patch(
        &self,
        base_commit: &str,
        branch: &str,
        scratch: Option<&ScratchObjects>,
    ) -> Result<bool> {
        let git = self.git();
        let fork = git.run_unchecked(
            &git.command(["merge-base", base_commit, branch])
                .cwd(self.root()),
        )?;
        if !fork.status.success() {
            return Ok(false);
        }
        let fork = fork.stdout_lossy().trim().to_owned();
        // The branch's whole change as one commit on the fork point; Git
        // marks it "-" when `base` has a commit with the same patch.
        let mut command = git.command([
            "commit-tree",
            &format!("{branch}^{{tree}}"),
            "-p",
            &fork,
            "-m",
            "squashed",
            "--no-gpg-sign",
        ]);
        if let Some(scratch) = scratch {
            command = scratch.apply(command);
        }
        let squashed = git.run(
            &command
                // Fixed, so the same branch makes the same object.
                .env("GIT_AUTHOR_NAME", "Bonsai")
                .env("GIT_AUTHOR_EMAIL", "bonsai@localhost")
                .env("GIT_AUTHOR_DATE", "@0 +0000")
                .env("GIT_COMMITTER_NAME", "Bonsai")
                .env("GIT_COMMITTER_EMAIL", "bonsai@localhost")
                .env("GIT_COMMITTER_DATE", "@0 +0000")
                .cwd(self.root()),
        )?;
        let mut command = git.command(["cherry", base_commit, squashed.stdout_lossy().trim()]);
        if let Some(scratch) = scratch {
            command = scratch.apply(command);
        }
        let cherry = git.run(&command.cwd(self.root()))?;
        Ok(cherry.stdout_lossy().trim_start().starts_with('-'))
    }

    /// Switches to a local branch. Check [`Error::checkout_blocker`] when
    /// local changes are in the way.
    pub fn checkout_branch(&self, name: &str) -> Result<()> {
        self.run_args(["switch", "--no-guess", name])
    }

    /// Creates `local` tracking `remote/branch` and switches to it. The
    /// remote-tracking branch is named in full, so a local branch or tag
    /// called `remote/branch` can't stand in for it.
    pub fn checkout_remote_branch(&self, remote: &str, branch: &str, local: &str) -> Result<()> {
        self.run_args([
            "switch",
            "-c",
            local,
            "--track",
            &format!("refs/remotes/{remote}/{branch}"),
        ])
    }

    /// Detaches HEAD at a revision.
    pub fn checkout_detached(&self, revision: &str) -> Result<()> {
        self.run_args(["switch", "--detach", revision])
    }

    /// Sets (`Some("origin/main")`) or removes a branch's upstream.
    pub fn set_upstream(&self, branch: &str, upstream: Option<&str>) -> Result<()> {
        match upstream {
            Some(upstream) => {
                self.run_args(["branch", &format!("--set-upstream-to={upstream}"), branch])
            }
            None => self.run_args(["branch", "--unset-upstream", branch]),
        }
    }

    /// Creates a tag at `target` (HEAD when `None`). A message makes it an
    /// annotated tag.
    pub fn create_tag(
        &self,
        name: &str,
        target: Option<&str>,
        message: Option<&str>,
    ) -> Result<()> {
        let mut args = vec!["tag"];
        if message.is_some() {
            args.extend(["-a", "--cleanup=whitespace", "-F", "-"]);
        } else {
            // A lightweight tag can't be signed: with `tag.gpgSign` on, Git
            // would otherwise ask for a message in an editor that never opens.
            args.push("--no-sign");
        }
        args.extend(["--", name]);
        args.extend(target);
        let mut command = self.git().command(args).cwd(self.root());
        if let Some(message) = message {
            command = command.stdin(message.as_bytes().to_vec());
        }
        self.git().run(&command)?;
        Ok(())
    }

    /// Moves tag `name` to `target`. An annotated tag stays annotated,
    /// with its message, and is signed again if it was signed (the tagger
    /// and date become yours and now); a lightweight tag stays lightweight.
    /// Git's reflog keeps no record of tags, so Undo is what brings it back.
    ///
    /// # Errors
    /// When the tag doesn't exist, `target` isn't a commit, or signing
    /// fails.
    pub fn move_tag(&self, name: &str, target: &str) -> Result<()> {
        if name.starts_with('-') || target.starts_with('-') {
            return Err(crate::Error::Refused(format!("{name} isn't a tag.")));
        }
        let git = self.git();
        let refname = format!("refs/tags/{name}");
        let run = |args: &[&str]| -> Result<String> {
            Ok(git
                .run(&git.command(args).cwd(self.root()))?
                .stdout_lossy()
                .trim_end()
                .to_owned())
        };
        let kind = run(&["cat-file", "-t", &refname])
            .map_err(|_| crate::Error::Refused(format!("There's no tag called {name}.")))?;
        let commit = run(&["rev-parse", "--verify", &format!("{target}^{{commit}}")])?;
        if kind != "tag" {
            run(&["tag", "-f", "--no-sign", "--", name, &commit])?;
            return Ok(());
        }
        // The message exactly as written, without its signature, which
        // can't carry over: `%(contents)` would fold a wrapped subject and
        // `--cleanup=strip` would drop lines starting with `#`.
        let raw = git.run(&git.command(["cat-file", "tag", &refname]).cwd(self.root()))?;
        let (message, signed) = tag_message(&raw.stdout);
        let mut args = vec!["tag", "-f", "-a", "--cleanup=verbatim", "-F", "-"];
        args.push(if signed { "-s" } else { "--no-sign" });
        args.extend(["--", name, &commit]);
        git.run(&git.command(args).stdin(message).cwd(self.root()))
            .map_err(|error| {
                if signed {
                    crate::Error::Refused(format!(
                        "{name} is signed, and signing it again failed, so it stays where it was. Check your signing key in Settings. ({error})"
                    ))
                } else {
                    error
                }
            })?;
        Ok(())
    }

    pub fn delete_tag(&self, name: &str) -> Result<()> {
        self.run_args(["tag", "-d", "--", name])
    }

    /// Stashes every change, untracked files included, with a message.
    pub fn stash_all(&self, message: &str) -> Result<()> {
        self.run_args(["stash", "push", "--include-untracked", "-m", message])
    }
}

/// A raw tag object's message, without the headers or a trailing
/// signature, and whether it had one.
fn tag_message(raw: &[u8]) -> (Vec<u8>, bool) {
    let body = raw
        .windows(2)
        .position(|pair| pair == b"\n\n")
        .map_or(&raw[raw.len()..], |at| &raw[at + 2..]);
    let signature = [
        &b"-----BEGIN PGP SIGNATURE-----"[..],
        b"-----BEGIN SSH SIGNATURE-----",
        b"-----BEGIN SIGNED MESSAGE-----",
    ]
    .iter()
    .filter_map(|marker| {
        // A signature starts a line of its own.
        (0..body.len())
            .find(|&at| (at == 0 || body[at - 1] == b'\n') && body[at..].starts_with(marker))
    })
    .min();
    match signature {
        Some(at) => (body[..at].to_vec(), true),
        None => (body.to_vec(), false),
    }
}

/// `refs/remotes/origin/main` as `origin/main`, `refs/heads/main` as
/// `main`; anything else as it is.
pub(crate) fn short_ref(full: &str) -> &str {
    full.strip_prefix("refs/remotes/")
        .or_else(|| full.strip_prefix("refs/heads/"))
        .unwrap_or(full)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_squash_merged_branch_by_its_patch() {
        let dir = tempfile::tempdir().unwrap();
        let git = crate::Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            let mut full = vec!["-c", "user.name=Ada", "-c", "user.email=a@example.com"];
            full.extend(args);
            git.run(&git.command(full).cwd(dir.path())).unwrap();
        };
        let write = |text: &str| std::fs::write(dir.path().join("a.txt"), text).unwrap();
        write("1\n");
        run(&["add", "-A"]);
        run(&["commit", "-qm", "base"]);
        run(&["switch", "-qc", "topic"]);
        write("1\n2\n");
        run(&["commit", "-qam", "two"]);
        write("1\n2\n3\n");
        run(&["commit", "-qam", "three"]);
        run(&["switch", "-qc", "other", "main"]);
        write("1\nx\n");
        run(&["commit", "-qam", "other"]);
        run(&["switch", "-q", "main"]);
        run(&["merge", "-q", "--squash", "topic"]);
        run(&["commit", "-qm", "squash"]);

        let by_patch = |name: &str| {
            repository
                .changes_in_by_patch("main^{commit}", &format!("refs/heads/{name}"), None)
                .unwrap()
        };
        assert!(by_patch("topic"));
        assert!(!by_patch("other"));
    }

    #[test]
    fn ref_names_follow_git_rules() {
        for good in ["main", "feature/login", "v1.2.3", "fix-#12", "ünïcode"] {
            assert!(is_valid_ref_name(good), "{good}");
        }
        for bad in [
            "", "@", "-x", "a..b", "a b", "a~1", "a^", "a:b", "a?", "a*", "a[b", "a\\b", "a/",
            "/a", "a//b", ".hidden", "a/.b", "a.lock", "a.", "a@{1}", "tab\t",
        ] {
            assert!(!is_valid_ref_name(bad), "{bad:?}");
        }
    }
}

//! Creating, renaming, deleting and switching branches, and managing tags.

use std::{ffi::OsString, path::PathBuf};

use crate::{Error, Repository, Result};

/// The first Git whose `merge-tree` can merge without a work tree.
const MERGE_TREE_SINCE: crate::GitVersion = crate::GitVersion::new(2, 38, 0);

/// Why a branch looks ready to delete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaleReason {
    /// Every commit on it is in the base branch.
    Merged,
    /// Its commits aren't in the base branch, but what they change is,
    /// as after a squash merge or a rebase merge of its pull request.
    ChangesInBase,
    /// Its upstream branch was deleted on the remote, usually after its pull
    /// request merged; its commits may not be in the base branch.
    UpstreamGone,
}

/// A local branch that looks ready to delete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaleBranch {
    pub name: String,
    pub reason: StaleReason,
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
    fn branch_in_use(&self, branch: &str) -> Result<Option<String>> {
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
        self.run_args(["branch", "-m", "--", old, new])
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
        self.run_args(["branch", if force { "-D" } else { "-d" }, "--", name])
    }

    /// Local branches that can probably go: those whose commits are all in
    /// `base`, and those whose upstream was deleted on the remote. The
    /// current branch and `base` itself are left out.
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
        let merged = self.git().run(
            &self
                .git()
                .command(["branch", "--format=%(refname:short)", "--merged", base])
                .cwd(self.root()),
        )?;
        let merged = merged.stdout_lossy();
        let merged: Vec<&str> = merged.lines().map(str::trim).collect();
        // Squash merges usually land on the remote first, so look in the
        // base branch's upstream too.
        let upstream = self.git().run(
            &self
                .git()
                .command([
                    "for-each-ref",
                    "--format=%(upstream)",
                    &format!("refs/heads/{base}"),
                ])
                .cwd(self.root()),
        )?;
        let mut bases = vec![format!("refs/heads/{base}")];
        bases.extend(Some(upstream.stdout_lossy().trim().to_owned()).filter(|u| !u.is_empty()));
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
            let reason = if merged.contains(&name) {
                StaleReason::Merged
            } else if bases
                .iter()
                .any(|base| self.changes_in(base, name).unwrap_or(false))
            {
                StaleReason::ChangesInBase
            } else if track == "[gone]" {
                StaleReason::UpstreamGone
            } else {
                continue;
            };
            stale.push(StaleBranch {
                name: name.to_owned(),
                reason,
            });
        }
        Ok(stale)
    }

    /// Whether everything branch `name` changes since it left `base` is
    /// already in `base`, as after a squash merge: merging it would
    /// change nothing. With Git 2.38 or later this is first a trial merge
    /// with `merge-tree`, which sees through later changes to other lines;
    /// then the branch's whole change, as one patch, is looked for among
    /// the commits on `base` (`git cherry`), which finds a squash commit
    /// even when `base` changed the same lines since.
    fn changes_in(&self, base: &str, name: &str) -> Result<bool> {
        let git = self.git();
        let branch = format!("refs/heads/{name}");
        let base_commit = format!("{base}^{{commit}}");
        if git.version() >= MERGE_TREE_SINCE {
            let merge = git.run_unchecked(
                &git.command([
                    "merge-tree",
                    "--write-tree",
                    "--no-messages",
                    &base_commit,
                    &branch,
                ])
                .env("GIT_NO_LAZY_FETCH", "1")
                .cwd(self.root()),
            )?;
            if merge.status.code() == Some(0) {
                let merged_tree = merge
                    .stdout_lossy()
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                let base_tree = git.run(
                    &git.command(["rev-parse", &format!("{base}^{{tree}}")])
                        .cwd(self.root()),
                )?;
                if !merged_tree.is_empty() && merged_tree == base_tree.stdout_lossy().trim() {
                    return Ok(true);
                }
            }
        }
        // When `base` later changed the same lines, the trial merge
        // conflicts, but the squash commit still has the branch's patch.
        self.changes_in_by_patch(&base_commit, &branch)
    }

    /// Whether `base` has a commit with the same patch as all of `branch`
    /// since they forked.
    fn changes_in_by_patch(&self, base_commit: &str, branch: &str) -> Result<bool> {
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
        let squashed = git.run(
            &git.command([
                "commit-tree",
                &format!("{branch}^{{tree}}"),
                "-p",
                &fork,
                "-m",
                "squashed",
                "--no-gpg-sign",
            ])
            .env("GIT_AUTHOR_NAME", "Bonsai")
            .env("GIT_AUTHOR_EMAIL", "bonsai@localhost")
            .env("GIT_COMMITTER_NAME", "Bonsai")
            .env("GIT_COMMITTER_EMAIL", "bonsai@localhost")
            .cwd(self.root()),
        )?;
        let cherry = git.run(
            &git.command(["cherry", base_commit, squashed.stdout_lossy().trim()])
                .cwd(self.root()),
        )?;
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
            args.extend(["-a", "--cleanup=strip", "-F", "-"]);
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

    pub fn delete_tag(&self, name: &str) -> Result<()> {
        self.run_args(["tag", "-d", "--", name])
    }

    /// Stashes every change, untracked files included, with a message.
    pub fn stash_all(&self, message: &str) -> Result<()> {
        self.run_args(["stash", "push", "--include-untracked", "-m", message])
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
                .changes_in_by_patch("main^{commit}", &format!("refs/heads/{name}"))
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

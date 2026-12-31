//! Linked worktrees: more than one branch checked out at once, each in its
//! own folder.

use std::path::{Path, PathBuf};

use crate::{Oid, Repository, Result};

/// One working tree of the repository, as `git worktree list` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    /// `None` for a bare repository's entry.
    pub head: Option<Oid>,
    /// The checked-out branch's short name, or `None` when detached or bare.
    pub branch: Option<String>,
    pub bare: bool,
    /// The repository's own folder, as opposed to a linked worktree.
    pub main: bool,
    /// Why the worktree is locked, when it is (the reason may be empty).
    pub locked: Option<String>,
    /// Its folder is gone; `git worktree prune` would remove the entry.
    pub prunable: bool,
}

/// What a new worktree checks out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NewWorktree {
    /// An existing local branch that is not checked out elsewhere.
    Branch(String),
    /// A new branch at `start` (a revision; `None` is HEAD).
    NewBranch { name: String, start: Option<String> },
    /// A revision, detached.
    Detached(String),
}

/// Parses `git worktree list --porcelain`.
#[must_use]
pub fn parse_worktrees(text: &str) -> Vec<Worktree> {
    let mut list = Vec::new();
    for block in text.split("\n\n") {
        let mut worktree: Option<Worktree> = None;
        for line in block.lines() {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            if key == "worktree" {
                worktree = Some(Worktree {
                    path: PathBuf::from(value),
                    head: None,
                    branch: None,
                    bare: false,
                    main: list.is_empty(),
                    locked: None,
                    prunable: false,
                });
                continue;
            }
            let Some(worktree) = worktree.as_mut() else {
                continue;
            };
            match key {
                "HEAD" => worktree.head = Some(Oid::new(value)),
                "branch" => {
                    worktree.branch = Some(
                        value
                            .strip_prefix("refs/heads/")
                            .unwrap_or(value)
                            .to_owned(),
                    );
                }
                "bare" => worktree.bare = true,
                "locked" => worktree.locked = Some(value.to_owned()),
                "prunable" => worktree.prunable = true,
                _ => {}
            }
        }
        list.extend(worktree);
    }
    list
}

impl Repository {
    /// Every worktree, the main one first.
    ///
    /// # Errors
    /// When Git fails.
    pub fn worktrees(&self) -> Result<Vec<Worktree>> {
        let git = self.git();
        let output = git.run(
            &git.command(["worktree", "list", "--porcelain"])
                .cwd(self.root()),
        )?;
        Ok(parse_worktrees(&output.stdout_lossy()))
    }

    /// Creates a worktree at `path` (which must not exist or be empty).
    ///
    /// # Errors
    /// When Git refuses, for example because the branch is checked out
    /// elsewhere.
    pub fn add_worktree(&self, path: &Path, what: &NewWorktree) -> Result<()> {
        let mut args: Vec<String> = vec!["worktree".into(), "add".into()];
        match what {
            NewWorktree::Branch(name) => {
                args.push(path.to_string_lossy().into_owned());
                args.push(name.clone());
            }
            NewWorktree::NewBranch { name, start } => {
                args.push("-b".into());
                args.push(name.clone());
                args.push(path.to_string_lossy().into_owned());
                args.extend(start.clone());
            }
            NewWorktree::Detached(revision) => {
                args.push("--detach".into());
                args.push(path.to_string_lossy().into_owned());
                args.push(revision.clone());
            }
        }
        let git = self.git();
        git.run(&git.command(args).cwd(self.root()))?;
        Ok(())
    }

    /// A commit that only the linked worktree at `path` names, as
    /// `abc1234 Summary`: one its detached HEAD or its bisect has, and no
    /// branch, tag, remote branch or other worktree. Removing the worktree
    /// would leave nothing pointing at it. `None` when there's none, or
    /// Git lists no worktree at `path`.
    ///
    /// # Errors
    /// When Git fails.
    pub(crate) fn unnamed_commit(&self, path: &Path) -> Result<Option<String>> {
        let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let wanted = real(path);
        let list = self.worktrees()?;
        let Some(target) = list
            .iter()
            .position(|worktree| !worktree.main && real(&worktree.path) == wanted)
        else {
            return Ok(None);
        };
        self.unnamed_commit_of(&list, target)
    }

    /// [`Self::unnamed_commit`] for `list[target]`.
    fn unnamed_commit_of(&self, list: &[Worktree], target: usize) -> Result<Option<String>> {
        let born = |oid: &&Oid| oid.as_str().bytes().any(|byte| byte != b'0');
        let git = self.git();
        let mut args = vec![
            "rev-list".to_owned(),
            "--max-count=1".to_owned(),
            // A mark can outlive its commit: `git gc` in another worktree
            // doesn't look at it. Nothing is left to save then.
            "--ignore-missing".to_owned(),
        ];
        let named = args.len();
        args.extend(list[target].head.iter().filter(born).map(Oid::to_string));
        // A bisect's marks are the worktree's own refs. Git reads them from
        // its folder; with that gone, they are still files in its record.
        let record = self.worktree_record(&list[target].path);
        let is_oid =
            |text: &String| text.len() >= 40 && text.bytes().all(|b| b.is_ascii_hexdigit());
        // Where a paused rebase or a bisect started, which HEAD has left.
        args.extend(
            record
                .iter()
                .flat_map(|record| {
                    [
                        "rebase-merge/orig-head",
                        "rebase-apply/orig-head",
                        "BISECT_START",
                    ]
                    .map(|name| record.join(name))
                })
                .filter_map(|file| std::fs::read_to_string(file).ok())
                .map(|oid| oid.trim().to_owned())
                .filter(is_oid),
        );
        if list[target].path.is_dir() {
            if let Ok(marks) = git.run(
                &git.command(["for-each-ref", "--format=%(objectname)", "refs/bisect/"])
                    .cwd(&list[target].path),
            ) {
                args.extend(marks.stdout_lossy().lines().map(str::to_owned));
            }
        } else if let Some(record) = record
            && let Ok(marks) = std::fs::read_dir(record.join("refs").join("bisect"))
        {
            args.extend(
                marks
                    .flatten()
                    .filter_map(|mark| std::fs::read_to_string(mark.path()).ok())
                    .map(|oid| oid.trim().to_owned())
                    .filter(is_oid),
            );
        }
        if args.len() == named {
            return Ok(None);
        }
        // Bonsai keeps a ref for each pull request it fetched.
        args.extend(
            [
                "--not",
                "--branches",
                "--tags",
                "--remotes",
                "--glob=refs/bonsai/pull/*",
            ]
            .map(str::to_owned),
        );
        // Another worktree's HEAD names commits too, unless its folder is
        // gone and a prune would forget it as well.
        args.extend(
            list.iter()
                .enumerate()
                .filter(|(index, other)| *index != target && !other.prunable)
                .filter_map(|(_, other)| other.head.as_ref())
                .filter(born)
                .map(Oid::to_string),
        );
        let found = git.run(&git.command(args).cwd(self.root()))?;
        let Some(oid) = found.stdout_lossy().lines().next().map(str::to_owned) else {
            return Ok(None);
        };
        let shown = git.run(
            &git.command(["log", "-1", "--no-show-signature", "--format=%h %s", &oid])
                .cwd(self.root()),
        )?;
        Ok(Some(shown.stdout_lossy().trim().to_owned()))
    }

    /// The folder in this repository's Git folder that holds the linked
    /// worktree at `path`, there or not.
    fn worktree_record(&self, path: &Path) -> Option<PathBuf> {
        let real = |path: &Path| {
            // The folder can be gone, but not what holds it.
            let parent = path.parent().and_then(|parent| parent.canonicalize().ok());
            match (parent, path.file_name()) {
                (Some(parent), Some(name)) => parent.join(name),
                _ => path.to_path_buf(),
            }
        };
        let wanted = real(path);
        std::fs::read_dir(self.common_dir().join("worktrees"))
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .find(|record| {
                std::fs::read_to_string(record.join("gitdir")).is_ok_and(|gitdir| {
                    record
                        .join(gitdir.trim())
                        .parent()
                        .is_some_and(|folder| real(folder) == wanted)
                })
            })
    }

    /// Whether removing the worktree at `path` would delete work that Git
    /// wouldn't mention: edits to files whose changes are skipped or assumed not to
    /// exist, or the changes a paused rebase put aside.
    #[must_use]
    pub fn worktree_hides_work(&self, path: &Path) -> bool {
        let set_aside = self.worktree_record(path).is_some_and(|record| {
            ["rebase-merge", "rebase-apply"]
                .iter()
                .any(|folder| record.join(folder).join("autostash").exists())
                || record.join("MERGE_AUTOSTASH").exists()
        });
        set_aside
            || Self::open(self.git(), path).is_ok_and(|worktree| worktree.has_skipped_changes())
    }

    /// Removes the linked worktree at `path` and its folder. Without
    /// `force`, Git refuses while it has changes or untracked files.
    ///
    /// # Errors
    /// When Git refuses, or the worktree has commits nothing else names,
    /// `force` or not: see [`Self::unnamed_commit`].
    pub fn remove_worktree(&self, path: &Path, force: bool) -> Result<()> {
        if let Some(commit) = self.unnamed_commit(path)? {
            return Err(crate::Error::Refused(format!(
                "{} has commits no branch has, such as {commit}. Make a branch {}, then remove it.",
                path.display(),
                if path.is_dir() {
                    "for them there"
                } else {
                    "at that commit"
                }
            )));
        }
        self.remove_worktree_unchecked(path, force)
    }

    /// [`Self::remove_worktree`] without looking for commits only it
    /// names: for a worktree just made, which has none of its own.
    pub(crate) fn remove_worktree_unchecked(&self, path: &Path, force: bool) -> Result<()> {
        // Untracked files count even when status is set not to show them.
        let mut args: Vec<String> = vec![
            "-c".into(),
            "status.showUntrackedFiles=normal".into(),
            "worktree".into(),
            "remove".into(),
        ];
        if force {
            args.push("--force".into());
        }
        args.push(path.to_string_lossy().into_owned());
        let git = self.git();
        git.run(&git.command(args).cwd(self.root()))?;
        Ok(())
    }

    /// Locks the linked worktree at `path`, so Git won't prune, move or
    /// remove it: for one on a removable drive or a network share.
    ///
    /// # Errors
    /// When Git refuses, for example because it's already locked.
    pub fn lock_worktree(&self, path: &Path) -> Result<()> {
        self.worktree_command(&["lock"], &[path])
    }

    /// Unlocks the worktree at `path`.
    ///
    /// # Errors
    /// When Git refuses, for example because it isn't locked.
    pub fn unlock_worktree(&self, path: &Path) -> Result<()> {
        self.worktree_command(&["unlock"], &[path])
    }

    /// Moves the linked worktree at `from` to `to`, which must not exist,
    /// keeping Git's records of it right.
    ///
    /// # Errors
    /// When `to` exists, or Git refuses: for the main worktree, a locked
    /// one, or one with submodules.
    pub fn move_worktree(&self, from: &Path, to: &Path) -> Result<()> {
        if to.exists() {
            return Err(crate::Error::Refused(format!(
                "{} already exists. Choose a new folder name.",
                to.display()
            )));
        }
        self.worktree_command(&["move"], &[from, to])
    }

    /// Reconnects the worktree Git knows at `entry`, whose folder was moved
    /// or renamed outside Bonsai, to its new location `path`.
    ///
    /// # Errors
    /// When `path` isn't that worktree of this repository, or Git fails.
    pub fn repair_worktree(&self, entry: &Path, path: &Path) -> Result<()> {
        let not_ours = || {
            crate::Error::Refused(format!(
                "{} isn't a worktree of this repository.",
                path.display()
            ))
        };
        let link = std::fs::read_to_string(path.join(".git")).unwrap_or_default();
        let gitdir = link
            .strip_prefix("gitdir:")
            .map(str::trim)
            .ok_or_else(not_ours)?;
        // Relative with worktree.useRelativePaths.
        let gitdir = path.join(gitdir);
        let git = self.git();
        let common = git.run(
            &git.command(["rev-parse", "--path-format=absolute", "--git-common-dir"])
                .cwd(self.root()),
        )?;
        let common = PathBuf::from(common.stdout_lossy().trim());
        let parent = gitdir
            .parent()
            .filter(|parent| parent.ends_with("worktrees"));
        let id = gitdir.file_name().ok_or_else(not_ours)?;
        let ours = match parent.and_then(|parent| parent.parent()) {
            // Where it points still exists, so it must be this repository.
            Some(repository) if repository.exists() => {
                repository.canonicalize().ok() == common.canonicalize().ok()
            }
            // This repository moved too: Git matches it by the worktree's id.
            Some(_) => common.join("worktrees").join(id).is_dir(),
            None => false,
        };
        if !ours {
            return Err(not_ours());
        }
        if !common.join("worktrees").join(id).is_dir() {
            return Err(crate::Error::Refused(format!(
                "Git has forgotten the worktree in {}. Add it again as a new worktree.",
                path.display()
            )));
        }
        self.worktree_command(&["repair"], &[path])?;
        let found = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let still_missing = self
            .worktrees()?
            .iter()
            .any(|worktree| worktree.path == entry && worktree.path != found);
        if still_missing {
            return Err(crate::Error::Refused(format!(
                "{} is a different worktree, not the one that was in {}.",
                path.display(),
                entry.display()
            )));
        }
        Ok(())
    }

    fn worktree_command(&self, args: &[&str], paths: &[&Path]) -> Result<()> {
        let mut command: Vec<std::ffi::OsString> = vec!["worktree".into()];
        command.extend(args.iter().map(std::ffi::OsString::from));
        command.push("--".into());
        command.extend(paths.iter().map(|path| path.as_os_str().to_owned()));
        let git = self.git();
        git.run(&git.command(command).cwd(self.root()))?;
        Ok(())
    }

    /// Forgets worktrees whose folders were deleted. Changes a paused
    /// rebase set aside in one become a stash.
    ///
    /// # Errors
    /// When Git fails, or one of them has commits nothing else names: see
    /// [`Self::unnamed_commit`].
    pub fn prune_worktrees(&self) -> Result<()> {
        let list = self.worktrees()?;
        for (index, worktree) in list.iter().enumerate() {
            // A locked one stays, whatever became of its folder.
            if !worktree.prunable || worktree.locked.is_some() {
                continue;
            }
            if let Some(commit) = self.unnamed_commit_of(&list, index)? {
                return Err(crate::Error::Refused(format!(
                    "The worktree that was in {} has commits no branch has, such as {commit}. Make a branch at that commit, then try again.",
                    worktree.path.display()
                )));
            }
        }
        let git = self.git();
        // What a rebase set aside there becomes a stash, which every
        // worktree shares.
        for worktree in list
            .iter()
            .filter(|worktree| worktree.prunable && worktree.locked.is_none())
        {
            let Some(record) = self.worktree_record(&worktree.path) else {
                continue;
            };
            for file in [
                "rebase-merge/autostash",
                "rebase-apply/autostash",
                "MERGE_AUTOSTASH",
            ] {
                let Ok(oid) = std::fs::read_to_string(record.join(file)) else {
                    continue;
                };
                // One `git gc` removed can't be kept, nor anything else in it.
                let there = git.run_unchecked(
                    &git.command(["cat-file", "-e", &format!("{}^{{commit}}", oid.trim())])
                        .cwd(self.root()),
                )?;
                if !there.status.success() {
                    continue;
                }
                let message = format!("Set aside in {}", worktree.path.display());
                git.run(
                    &git.command(["stash", "store", "-m", message.as_str(), oid.trim()])
                        .cwd(self.root()),
                )?;
                // Once, even if forgetting the worktree fails.
                let _ = std::fs::remove_file(record.join(file));
            }
        }
        git.run(&git.command(["worktree", "prune"]).cwd(self.root()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_porcelain_list() {
        let text = "worktree /src/app\nHEAD 1111111111111111111111111111111111111111\nbranch refs/heads/main\n\nworktree /src/app-login\nHEAD 2222222222222222222222222222222222222222\nbranch refs/heads/feature/login\nlocked on a USB drive\n\nworktree /tmp/gone\nHEAD 3333333333333333333333333333333333333333\ndetached\nprunable gitdir file points to non-existent location\n\n";
        let list = parse_worktrees(text);
        assert_eq!(list.len(), 3);
        assert!(list[0].main && !list[1].main);
        assert_eq!(list[0].branch.as_deref(), Some("main"));
        assert_eq!(list[1].branch.as_deref(), Some("feature/login"));
        assert_eq!(list[1].locked.as_deref(), Some("on a USB drive"));
        assert_eq!(list[2].branch, None);
        assert!(list[2].prunable);
        assert_eq!(list[2].path, PathBuf::from("/tmp/gone"));
    }
}

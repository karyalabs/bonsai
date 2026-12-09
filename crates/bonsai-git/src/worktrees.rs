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

    /// Removes the linked worktree at `path` and its folder. Without
    /// `force`, Git refuses while it has changes or untracked files.
    ///
    /// # Errors
    /// When Git refuses.
    pub fn remove_worktree(&self, path: &Path, force: bool) -> Result<()> {
        let mut args: Vec<String> = vec!["worktree".into(), "remove".into()];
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

    /// Reconnects a worktree whose folder was moved or renamed outside
    /// Bonsai, given its new location.
    ///
    /// # Errors
    /// When `path` isn't a worktree of this repository, or Git fails.
    pub fn repair_worktree(&self, path: &Path) -> Result<()> {
        let link = std::fs::read_to_string(path.join(".git")).unwrap_or_default();
        let Some(gitdir) = link.strip_prefix("gitdir:").map(str::trim) else {
            return Err(crate::Error::Refused(format!(
                "{} isn't a linked worktree: its .git isn't a link to a repository.",
                path.display()
            )));
        };
        let git = self.git();
        let common = git.run(
            &git.command(["rev-parse", "--path-format=absolute", "--git-common-dir"])
                .cwd(self.root()),
        )?;
        let common = PathBuf::from(common.stdout_lossy().trim());
        let gitdir = Path::new(gitdir);
        let ours = gitdir.parent().is_some_and(|parent| {
            parent.ends_with("worktrees")
                && parent.parent().and_then(|p| p.canonicalize().ok()) == common.canonicalize().ok()
        });
        if !ours {
            return Err(crate::Error::Refused(format!(
                "{} is a worktree of another repository.",
                path.display()
            )));
        }
        self.worktree_command(&["repair"], &[path])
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

    /// Forgets worktrees whose folders were deleted.
    ///
    /// # Errors
    /// When Git fails.
    pub fn prune_worktrees(&self) -> Result<()> {
        let git = self.git();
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

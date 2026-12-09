//! Saving, applying, popping, dropping and reading stashes (CONTEXT.md:
//! Stash).

use std::path::PathBuf;

use crate::{DiffTarget, Error, Integration, Oid, Repository, Result};

/// How [`Repository::stash_with`] stashes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StashOptions {
    /// Stash untracked files too, and remove them.
    pub include_untracked: bool,
    /// Leave the staged changes in place as well as in the stash, so what
    /// is about to be committed can be built and tested on its own.
    pub keep_staged: bool,
    /// Stash only the staged changes, leaving everything else as it is
    /// (Git 2.35 or later). The other options don't apply then, and it
    /// can't be limited to some paths.
    pub only_staged: bool,
}

impl StashOptions {
    /// The oldest Git that stashes only staged changes.
    pub const ONLY_STAGED_SINCE: crate::GitVersion = crate::GitVersion::new(2, 35, 0);
}

/// The files a stash holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StashContents {
    /// Tracked files the stash changes.
    pub tracked: Vec<PathBuf>,
    /// Untracked files saved with the stash.
    pub untracked: Vec<PathBuf>,
}

/// The `On main: ` (or `WIP on main: `) that starts a stash message Git
/// wrote, as `On main: `; empty when there is none.
#[must_use]
pub fn stash_prefix(message: &str) -> String {
    for lead in ["WIP on ", "On "] {
        if let Some(rest) = message.strip_prefix(lead)
            && let Some((branch, _)) = rest.split_once(": ")
            && !branch.contains(' ')
        {
            return format!("On {branch}: ");
        }
    }
    String::new()
}

/// A stash message without [`stash_prefix`]: what the person wrote, or
/// the commit Git noted for a stash saved without a message.
#[must_use]
pub fn stash_title(message: &str) -> &str {
    let prefix = stash_prefix(message);
    if prefix.is_empty() {
        return message;
    }
    message.split_once(": ").map_or(message, |(_, rest)| rest)
}

fn nul_paths(bytes: &[u8]) -> Vec<PathBuf> {
    bytes
        .split(|&b| b == 0)
        .filter(|p| !p.is_empty())
        .map(crate::purge::bytes_to_path)
        .collect()
}

impl Repository {
    /// The `stash@{n}` name for `index`, after checking it still names
    /// `oid`, since the list shifts as stashes are saved and dropped.
    pub(crate) fn stash_ref(&self, index: usize, oid: &Oid) -> Result<String> {
        let name = format!("stash@{{{index}}}");
        let output = self.git().run_unchecked(
            &self
                .git()
                .command(["rev-parse", "--verify", "-q", &name])
                .cwd(self.root()),
        )?;
        if output.stdout_lossy().trim() == oid.as_str() {
            Ok(name)
        } else {
            Err(Error::Refused(
                "The stash list changed. Refresh and try again.".to_owned(),
            ))
        }
    }

    /// Stashes uncommitted changes with a message (Git writes one when it
    /// is empty), including untracked files when asked.
    pub fn stash_save(&self, message: &str, include_untracked: bool) -> Result<()> {
        self.stash_paths(message, include_untracked, &[])
    }

    /// Stashes only the changes to `paths` (all changes when empty), leaving
    /// the rest in the working tree.
    pub fn stash_paths(
        &self,
        message: &str,
        include_untracked: bool,
        paths: &[PathBuf],
    ) -> Result<()> {
        self.stash_with(
            message,
            StashOptions {
                include_untracked,
                ..StashOptions::default()
            },
            paths,
        )
    }

    /// [`Self::stash_paths`] with every option.
    pub fn stash_with(
        &self,
        message: &str,
        options: StashOptions,
        paths: &[PathBuf],
    ) -> Result<()> {
        let mut args = vec!["stash", "push"];
        if options.only_staged {
            if self.git().version() < StashOptions::ONLY_STAGED_SINCE {
                return Err(crate::Error::Refused(format!(
                    "Stashing only staged changes needs Git {} or later.",
                    StashOptions::ONLY_STAGED_SINCE
                )));
            }
            if !paths.is_empty() {
                return Err(crate::Error::Refused(
                    "Stashing only staged changes can't be limited to some files.".to_owned(),
                ));
            }
            args.push("--staged");
        } else {
            if options.include_untracked {
                args.push("--include-untracked");
            }
            if options.keep_staged {
                args.push("--keep-index");
            }
        }
        if !message.trim().is_empty() {
            args.extend(["-m", message.trim()]);
        }
        let mut args: Vec<std::ffi::OsString> = args.into_iter().map(Into::into).collect();
        if !paths.is_empty() {
            args.push("--".into());
            args.extend(paths.iter().map(|p| p.as_os_str().to_owned()));
        }
        let top = || {
            self.git()
                .run(
                    &self
                        .git()
                        .command(["rev-parse", "-q", "--verify", "refs/stash"])
                        .cwd(self.root()),
                )
                .ok()
                .map(|output| output.stdout_lossy().trim().to_owned())
        };
        let before = options.only_staged.then(top).flatten();
        match self.git().run(&self.git().command(args).cwd(self.root())) {
            Ok(_) => Ok(()),
            Err(crate::Error::Failed { record }) if options.only_staged => {
                // Git saves the stash before taking the staged changes out
                // of the files, and keeps it when that fails: drop it, so
                // nothing was stashed.
                if top() != before {
                    let _ = self
                        .git()
                        .run(&self.git().command(["stash", "drop", "-q"]).cwd(self.root()));
                }
                Err(crate::Error::Refused(
                    if record.stdout.contains("No staged changes")
                        || record.stderr.contains("No staged changes")
                    {
                        "Nothing is staged, so there's nothing to stash.".to_owned()
                    } else {
                        "Some files have unstaged changes next to their staged ones, so the staged changes can't be set aside on their own. Nothing was stashed."
                            .to_owned()
                    },
                ))
            }
            Err(error) => Err(error),
        }
    }

    /// Applies a stash to the work tree; `pop` also drops it when it applied
    /// cleanly. Conflicts leave markers in the files and keep the stash.
    pub fn stash_apply(&self, index: usize, oid: &Oid, pop: bool) -> Result<Integration> {
        let name = self.stash_ref(index, oid)?;
        let verb = if pop { "pop" } else { "apply" };
        match self
            .git()
            .run(&self.git().command(["stash", verb, &name]).cwd(self.root()))
        {
            Ok(_) => Ok(Integration::Completed),
            Err(error @ Error::Failed { .. }) => {
                let conflicts = self.git().run(
                    &self
                        .git()
                        .command(["diff", "--name-only", "--diff-filter=U", "-z"])
                        .cwd(self.root()),
                )?;
                if conflicts.stdout.is_empty() {
                    Err(error)
                } else {
                    Ok(Integration::Conflicts)
                }
            }
            Err(error) => Err(error),
        }
    }

    /// Starts branch `name` at the commit the stash was made on, applies
    /// the stash there and drops it, as `git stash branch` does. A stash
    /// that no longer applies where it was made never fails this way.
    pub fn stash_branch(&self, name: &str, index: usize, oid: &Oid) -> Result<()> {
        let stash = self.stash_ref(index, oid)?;
        self.git().run(
            &self
                .git()
                .command(["stash", "branch", name, &stash])
                .cwd(self.root()),
        )?;
        Ok(())
    }

    /// Gives a stash a new message. Git can't edit one in place, so the
    /// stash is stored again under the new message, moving to the top of
    /// the list, before the old entry is dropped. The `On branch:` prefix
    /// Git wrote stays.
    pub fn stash_rename(
        &self,
        index: usize,
        oid: &Oid,
        current: &str,
        message: &str,
    ) -> Result<()> {
        self.stash_ref(index, oid)?;
        let message = format!("{}{}", stash_prefix(current), message.trim());
        self.git().run(
            &self
                .git()
                .command(["stash", "store", "-m", &message, oid.as_str()])
                .cwd(self.root()),
        )?;
        // Storing put it at the top, so the old entry moved down one.
        self.stash_drop(index + 1, oid)
    }

    pub fn stash_drop(&self, index: usize, oid: &Oid) -> Result<()> {
        let name = self.stash_ref(index, oid)?;
        self.git().run(
            &self
                .git()
                .command(["stash", "drop", "-q", &name])
                .cwd(self.root()),
        )?;
        Ok(())
    }

    /// The tracked and untracked files a stash holds.
    pub fn stash_contents(&self, oid: &Oid) -> Result<StashContents> {
        let tracked = self.git().run(
            &self
                .git()
                .command([
                    "diff",
                    "--name-only",
                    "-z",
                    "--no-renames",
                    &format!("{oid}^1"),
                    oid.as_str(),
                ])
                .cwd(self.root()),
        )?;
        // The untracked files live in a third parent, when there is one.
        let untracked = self.git().run_unchecked(
            &self
                .git()
                .command(["ls-tree", "-r", "-z", "--name-only", &format!("{oid}^3")])
                .cwd(self.root()),
        )?;
        Ok(StashContents {
            tracked: nul_paths(&tracked.stdout),
            untracked: if untracked.status.success() {
                nul_paths(&untracked.stdout)
            } else {
                Vec::new()
            },
        })
    }
}

/// The diff of a stash's tracked changes.
#[must_use]
pub fn stash_diff(oid: &Oid) -> DiffTarget {
    DiffTarget::Range {
        from: Oid::new(format!("{oid}^1")),
        to: oid.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_the_branch_git_wrote_from_the_message() {
        assert_eq!(stash_prefix("On main: tidy up"), "On main: ");
        assert_eq!(stash_prefix("WIP on fix/age: 1a2b3c Fix"), "On fix/age: ");
        assert_eq!(stash_prefix("renamed by hand"), "");
        assert_eq!(stash_prefix("Note: two words: here"), "");
        assert_eq!(stash_title("On main: tidy up"), "tidy up");
        assert_eq!(stash_title("WIP on main: 1a2b3c Fix"), "1a2b3c Fix");
        assert_eq!(stash_title("plain"), "plain");
    }
}

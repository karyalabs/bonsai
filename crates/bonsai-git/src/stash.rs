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

    /// Stashes some lines of the unstaged changes as a stash of their own,
    /// and takes them out of the work tree. `stage` is the lines as a patch
    /// onto the index (as staging them would apply it), `discard` the same
    /// lines as discarding them from the work tree would reverse-apply it.
    /// The stash is built on the last commit when the lines apply there,
    /// so applying it later brings back just these lines; otherwise on the
    /// staged version, as `git stash` would.
    ///
    /// # Errors
    /// When there is no commit yet, the lines don't apply, or Git fails.
    /// Nothing changes then.
    pub fn stash_lines(&self, message: &str, stage: &str, discard: &str) -> Result<()> {
        let git = self.git();
        let run = |args: &[&str]| -> Result<String> {
            Ok(git
                .run(&git.command(args).cwd(self.root()))?
                .stdout_lossy()
                .trim()
                .to_owned())
        };
        if stage
            .lines()
            .chain(discard.lines())
            .any(|line| line.starts_with("new file mode") || line.starts_with("deleted file mode"))
        {
            return Err(Error::Refused(
                "Lines of a new or deleted file can't be stashed on their own. Stash the whole file instead.".to_owned(),
            ));
        }
        let head = run(&["rev-parse", "--verify", "-q", "HEAD"])
            .map_err(|_| Error::Refused("Make a first commit before stashing lines.".to_owned()))?;
        let work_tree = self.work_tree()?.to_path_buf();
        // Check the lines can come out of the file before storing anything.
        let take_out = |check: bool| {
            let mut args = vec!["apply", "--reverse", "--whitespace=nowarn", "--recount"];
            if check {
                args.push("--check");
            }
            args.push("-");
            git.run(
                &git.command(args)
                    .cwd(&work_tree)
                    .stdin(discard.as_bytes().to_vec()),
            )
        };
        take_out(true).map_err(|_| {
            Error::Refused(
                "Those lines don't match the file any more. Refresh and try again.".to_owned(),
            )
        })?;
        let branch = run(&["symbolic-ref", "-q", "--short", "HEAD"])
            .unwrap_or_else(|_| "(no branch)".to_owned());
        let subject = run(&["log", "-1", "--format=%h %s", "HEAD"])?;
        let index = self
            .git_dir()
            .join(format!("bonsai-stash-lines-{}.index", std::process::id()));
        // The tree with the lines added onto `base`; None when they don't
        // apply there.
        let with_lines = |base: &str| -> Result<Option<String>> {
            let scratch = |command: crate::GitCommand| {
                git.run(
                    &command
                        .cwd(self.root())
                        .env("GIT_INDEX_FILE", index.as_os_str()),
                )
            };
            scratch(git.command(["read-tree", base]))?;
            match scratch(
                git.command(["apply", "--cached", "--whitespace=nowarn", "--recount", "-"])
                    .stdin(stage.as_bytes().to_vec()),
            ) {
                Ok(_) => Ok(Some(
                    scratch(git.command(["write-tree"]))?
                        .stdout_lossy()
                        .trim()
                        .to_owned(),
                )),
                Err(Error::Failed { .. }) => Ok(None),
                Err(error) => Err(error),
            }
        };
        let head_tree = run(&["rev-parse", "HEAD^{tree}"])?;
        let built = (|| -> Result<(String, String, String)> {
            if let Some(tree) = with_lines(&head_tree)? {
                return Ok((head.clone(), head_tree.clone(), tree));
            }
            // The lines only fit the staged version: base the stash on a
            // commit of it, so applying the stash brings back just them.
            let staged = run(&["write-tree"])?;
            let Some(tree) = with_lines(&staged)? else {
                return Err(Error::Refused(
                    "Those lines don't match the file any more. Refresh and try again.".to_owned(),
                ));
            };
            let base = run(&[
                "commit-tree",
                &staged,
                "-p",
                &head,
                "-m",
                &format!("staged on {branch}: {subject}"),
            ])?;
            Ok((base, staged, tree))
        })();
        let _ = std::fs::remove_file(&index);
        let (base, index_tree, lines_tree) = built?;
        let index_commit = run(&[
            "commit-tree",
            &index_tree,
            "-p",
            &base,
            "-m",
            &format!("index on {branch}: {subject}"),
        ])?;
        let title = if message.trim().is_empty() {
            format!("WIP on {branch}: {subject}")
        } else {
            format!("On {branch}: {}", message.trim())
        };
        let stash = run(&[
            "commit-tree",
            &lines_tree,
            "-p",
            &base,
            "-p",
            &index_commit,
            "-m",
            &title,
        ])?;
        run(&["stash", "store", "-m", &title, &stash])?;
        if let Err(error) = take_out(false) {
            // Keep the work tree and the stash list as they were.
            if run(&["rev-parse", "stash@{0}"]).is_ok_and(|top| top == stash) {
                let _ = run(&["stash", "drop", "-q", "stash@{0}"]);
            }
            return Err(error);
        }
        Ok(())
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
            // Names as they are, not patterns.
            args.extend(paths.iter().map(|p| {
                let mut spec = std::ffi::OsString::from(":(top,literal)");
                spec.push(p);
                spec
            }));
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
        // Git's messages in English, to recognise them.
        let command = self
            .git()
            .command(args)
            .env("LC_ALL", "C")
            .env("LANGUAGE", "C")
            .cwd(self.root());
        match self.git().run(&command) {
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
        self.stash_apply_with(index, oid, pop, false)
    }

    /// Like [`Self::stash_apply`], and when `keep_staged`, stages again
    /// what was staged when the stash was made (`--index`). When the staged
    /// part no longer applies, nothing changes and this says to apply
    /// without it.
    pub fn stash_apply_with(
        &self,
        index: usize,
        oid: &Oid,
        pop: bool,
        keep_staged: bool,
    ) -> Result<Integration> {
        let name = self.stash_ref(index, oid)?;
        let git = self.git();
        let unmerged = git.run(
            &git.command(["diff", "--name-only", "--diff-filter=U", "-z"])
                .cwd(self.root()),
        )?;
        if !unmerged.stdout.is_empty() {
            return Err(Error::Refused(
                "Some files still have conflicts. Resolve them, or abort what caused them, before applying a stash.".into(),
            ));
        }
        if keep_staged
            && !git
                .run_unchecked(
                    &git.command(["diff", "--cached", "--quiet"])
                        .cwd(self.root()),
                )?
                .status
                .success()
        {
            // Git resets the index to restage the stash's part, and a
            // failure after that would leave what's staged now unstaged.
            return Err(Error::Refused(
                "Something is staged already. Commit it or unstage it first, or use Apply, which leaves the staging alone.".into(),
            ));
        }
        let verb = if pop { "pop" } else { "apply" };
        let mut args = vec!["stash", verb];
        if keep_staged {
            args.push("--index");
        }
        args.push(&name);
        // Git's messages in English, to recognise them.
        let command = git
            .command(args)
            .env("LC_ALL", "C")
            .env("LANGUAGE", "C")
            .cwd(self.root());
        match git.run(&command) {
            Ok(_) => Ok(Integration::Completed),
            Err(Error::Failed { record })
                if keep_staged
                    && record
                        .stderr
                        .to_ascii_lowercase()
                        .contains("conflicts in index") =>
            {
                Err(Error::Refused(
                    "The staged part of this stash no longer applies, so nothing changed. Use Apply instead.".into(),
                ))
            }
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
    ///
    /// # Errors
    /// When the list changed, or Git can't store it. The stash is then
    /// still on the list, under its old message.
    pub fn stash_rename(
        &self,
        index: usize,
        oid: &Oid,
        current: &str,
        message: &str,
    ) -> Result<()> {
        self.stash_ref(index, oid)?;
        let message = format!("{}{}", stash_prefix(current), message.trim());
        let store = |message: &str| {
            self.git().run(
                &self
                    .git()
                    .command(["stash", "store", "-m", message, oid.as_str()])
                    .cwd(self.root()),
            )
        };
        if index > 0 {
            store(&message)?;
            // Storing put it at the top, so the old entry moved down one.
            return self.stash_drop(index + 1, oid);
        }
        // Git stores nothing for the stash already at the top, so that one
        // is dropped first. Its commit stays, and goes back under the old
        // message when the new one can't be stored.
        self.stash_drop(index, oid)?;
        if let Err(error) = store(&message) {
            store(current).map_err(|_| {
                Error::Refused(format!(
                    "The stash couldn't be stored again, and is off the list. Run `git stash store {oid}` in Terminal to put it back. {error}"
                ))
            })?;
            return Err(error);
        }
        Ok(())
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

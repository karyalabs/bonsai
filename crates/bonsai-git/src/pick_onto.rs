//! Copying commits onto a branch that isn't checked out, without switching
//! to it: each commit is merged onto the branch with `git merge-tree`,
//! committed with `git commit-tree`, and the branch moves once at the end.

use crate::merge_preview::Replayed;
use crate::{Error, GitVersion, Oid, Repository, Result};

/// The Git that copying onto another branch needs, for `merge-tree
/// --merge-base`.
pub const PICK_ONTO_SINCE: GitVersion = crate::REBASE_PREVIEW_SINCE;

/// What copying commits onto another branch did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickedOnto {
    /// The branch now ends with the copies. `copied` counts the commits
    /// that changed something there; the rest were already in it.
    Done { copied: usize, skipped: usize },
    /// A commit would conflict there; the branch didn't move.
    Conflicts {
        /// Which commit, counting from 1, oldest first.
        position: usize,
        oid: Oid,
        summary: String,
        files: Vec<String>,
    },
}

/// Whether a raw commit names an encoding other than UTF-8 in its header.
fn legacy_encoding(raw: &[u8]) -> bool {
    let header_end = raw
        .windows(2)
        .position(|w| w == b"\n\n")
        .unwrap_or(raw.len());
    raw[..header_end]
        .split(|&b| b == b'\n')
        .filter_map(|line| line.strip_prefix(b"encoding "))
        .any(|name| !name.eq_ignore_ascii_case(b"utf-8") && !name.eq_ignore_ascii_case(b"utf8"))
}

/// The message of a raw commit, as stored.
fn raw_message(raw: &[u8]) -> Vec<u8> {
    raw.windows(2)
        .position(|w| w == b"\n\n")
        .map_or_else(Vec::new, |at| raw[at + 2..].to_vec())
}

impl Repository {
    /// Copies `commits` (oldest first) onto the end of `branch`, a local
    /// branch that isn't checked out or being rebased or bisected
    /// anywhere, keeping each one's author and message, as cherry-picking
    /// onto it would. Nothing moves unless every commit applies cleanly,
    /// though a conflicting try leaves its objects for `git gc`. Commits
    /// that would change nothing there are left out. Hooks don't run, and
    /// merge attributes come from the checked-out tree.
    ///
    /// # Errors
    /// When Git is older than 2.40, the branch is in use, a commit is a
    /// merge or has no parent, signing fails, or the branch moved while
    /// copying.
    pub fn pick_onto(&self, branch: &str, commits: &[&str]) -> Result<PickedOnto> {
        let git = self.git();
        if git.version() < PICK_ONTO_SINCE {
            return Err(Error::Refused(
                "Copying commits onto another branch needs Git 2.40 or later.".into(),
            ));
        }
        let refname = format!("refs/heads/{branch}");
        let run = |args: &[&str]| git.run(&git.command(args).cwd(self.root()));
        let text =
            |args: &[&str]| -> Result<String> { Ok(run(args)?.stdout_lossy().trim().to_owned()) };
        if branch.starts_with('-')
            || run(&["check-ref-format", "--branch", branch]).is_err()
            || run(&["show-ref", "--verify", "--quiet", &refname]).is_err()
        {
            return Err(Error::Refused(format!("{branch} isn't a local branch.")));
        }
        // A branch that only points at another would move that one.
        let symbolic = git.run_unchecked(
            &git.command(["symbolic-ref", "-q", &refname])
                .cwd(self.root()),
        )?;
        if symbolic.status.success() {
            return Err(Error::Refused(format!(
                "{branch} stands for {}. Copy onto that branch instead.",
                symbolic
                    .stdout_lossy()
                    .trim()
                    .trim_start_matches("refs/heads/")
            )));
        }
        if let Some(place) = self.branch_in_use(&refname)? {
            return Err(Error::Refused(format!(
                "{branch} is {place}. Cherry-pick there instead."
            )));
        }
        let old = text(&["rev-parse", "--verify", &format!("{refname}^{{commit}}")])?;
        let sign = text(&["config", "--type=bool", "--default=false", "commit.gpgSign"])? == "true";
        if sign {
            // Sign once before anything is copied, so a missing key fails
            // here and not as a failed copy. The probe is left dangling.
            run(&[
                "commit-tree",
                "-S",
                "-p",
                &old,
                "-m",
                "probe",
                &format!("{old}^{{tree}}"),
            ])
            .map_err(|error| Error::Refused(format!("Git couldn't sign: {error}")))?;
        }
        let mut tip = old.clone();
        let (mut copied, mut skipped) = (0, 0);
        for (index, commit) in commits.iter().enumerate() {
            if commit.starts_with('-') {
                return Err(Error::Refused(format!("{commit} isn't a commit.")));
            }
            let oid = text(&["rev-parse", "--verify", &format!("{commit}^{{commit}}")])?;
            let parents = text(&["rev-list", "--parents", "-n", "1", &oid])?;
            // Author and date as UTF-8, whatever the commit was stored in.
            let about = run(&[
                "log",
                "-1",
                "--encoding=UTF-8",
                "--date=raw",
                "--format=%an%x00%ae%x00%ad%x00%s",
                &oid,
            ])?
            .stdout_lossy();
            let mut fields = about.trim_end_matches('\n').splitn(4, '\0');
            let (name, email, date, summary) = (
                fields.next().unwrap_or_default().to_owned(),
                fields.next().unwrap_or_default().to_owned(),
                fields.next().unwrap_or_default().to_owned(),
                fields.next().unwrap_or_default().to_owned(),
            );
            match parents.split_whitespace().count() {
                2 => {}
                1 => {
                    return Err(Error::Refused(format!(
                        "“{summary}” is the first commit, so there's nothing to copy it from."
                    )));
                }
                _ => {
                    return Err(Error::Refused(format!(
                        "“{summary}” is a merge. Switch to {branch} to cherry-pick it there."
                    )));
                }
            }
            let tree = match self.replay_commit(git, &tip, &oid, None, None)? {
                Replayed::Tree(tree) => tree,
                Replayed::Conflicts(files) => {
                    return Ok(PickedOnto::Conflicts {
                        position: index + 1,
                        oid: Oid::new(&oid),
                        summary,
                        files,
                    });
                }
            };
            if tree == text(&["rev-parse", &format!("{tip}^{{tree}}")])? {
                skipped += 1;
                continue;
            }
            let raw = run(&["cat-file", "commit", &oid])?.stdout;
            // Kept byte for byte, unless stored in another encoding:
            // then as UTF-8, as cherry-pick re-encodes it.
            let message = if legacy_encoding(&raw) {
                run(&["log", "-1", "--encoding=UTF-8", "--format=%B", &oid])?.stdout
            } else {
                raw_message(&raw)
            };
            let mut args = vec!["commit-tree", tree.as_str(), "-p", tip.as_str(), "-F", "-"];
            if sign {
                args.push("-S");
            }
            let made = git.run(
                &git.command(args)
                    .stdin(message)
                    .env("GIT_AUTHOR_NAME", &name)
                    .env("GIT_AUTHOR_EMAIL", &email)
                    .env("GIT_AUTHOR_DATE", format!("@{date}"))
                    .cwd(self.root()),
            )?;
            made.stdout_lossy().trim().clone_into(&mut tip);
            copied += 1;
        }
        if tip != old {
            let what = if copied == 1 {
                "1 commit".to_owned()
            } else {
                format!("{copied} commits")
            };
            // Only if the branch is still where it was.
            run(&[
                "update-ref",
                "-m",
                &format!("cherry-pick: {what} onto {branch}"),
                &refname,
                &tip,
                &old,
            ])?;
        }
        Ok(PickedOnto::Done { copied, skipped })
    }
}

#[cfg(test)]
mod tests {
    use super::{legacy_encoding, raw_message};

    #[test]
    fn reads_the_message_and_its_encoding() {
        let raw = b"tree abc\nauthor A <a@x> 1 +0000\nencoding ISO-8859-1\n\nSubject\n\nBody\n";
        assert!(legacy_encoding(raw));
        assert_eq!(raw_message(raw), b"Subject\n\nBody\n");
        assert!(!legacy_encoding(b"tree abc\nencoding UTF-8\n\nS\n"));
        assert!(!legacy_encoding(b"tree abc\n\nencoding latin1\n"));
    }
}

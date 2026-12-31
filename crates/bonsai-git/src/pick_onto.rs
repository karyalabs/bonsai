//! Changing a branch that isn't checked out, without switching to it:
//! copying commits onto it, or rebasing it. Each commit is merged on with
//! `git merge-tree`, committed with `git commit-tree`, and the branch moves
//! once at the end.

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

/// What copying commits onto a tip made.
pub(crate) enum Copied {
    Done {
        tip: String,
        copied: usize,
        skipped: usize,
        /// Each copied commit and its copy.
        pairs: Vec<(String, String)>,
    },
    Conflicts {
        position: usize,
        oid: Oid,
        summary: String,
        files: Vec<String>,
    },
}

/// How [`Repository::copy_commits`] words its refusals, and whether it
/// keeps commits that were empty to begin with.
#[derive(Clone, Copy)]
pub(crate) struct CopyHints<'a> {
    pub(crate) root: &'a str,
    pub(crate) merge: &'a str,
    pub(crate) keep_empty: bool,
}

/// What rebasing a branch that isn't checked out did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RebasedElsewhere {
    /// The branch already sits on `onto`; nothing moved.
    UpToDate,
    /// The branch now sits on the new base. `copied` counts its commits
    /// replayed there; `skipped` those the base already had.
    Done { copied: usize, skipped: usize },
    /// A commit would conflict on the new base; the branch didn't move.
    Conflicts {
        /// Which commit, counting from 1, oldest first, of `total`.
        position: usize,
        total: usize,
        oid: Oid,
        summary: String,
        files: Vec<String>,
    },
}

impl Repository {
    /// Copies `commits` (oldest first) onto the end of `branch`, a local
    /// branch that isn't checked out or being rebased or bisected
    /// anywhere, keeping each one's author and message, as cherry-picking
    /// onto it would. Nothing moves unless every commit applies cleanly,
    /// though a conflicting try leaves its objects for `git gc`. Commits
    /// that would change nothing there are left out, though one made empty
    /// on purpose comes along, as cherry-pick keeps it. Hooks don't run, and
    /// merge attributes come from the checked-out tree.
    ///
    /// # Errors
    /// When Git is older than 2.40, the branch is in use, a commit is a
    /// merge or has no parent, signing fails, or the branch moved while
    /// copying.
    pub fn pick_onto(&self, branch: &str, commits: &[&str]) -> Result<PickedOnto> {
        let (refname, old) = self.branch_to_move(branch, "Cherry-pick there instead.")?;
        let mut oids = Vec::with_capacity(commits.len());
        for commit in commits {
            if commit.starts_with('-') {
                return Err(Error::Refused(format!("{commit} isn't a commit.")));
            }
            oids.push(self.text(&["rev-parse", "--verify", &format!("{commit}^{{commit}}")])?);
        }
        let merge = format!("Switch to {branch} to cherry-pick it there.");
        let hints = CopyHints {
            root: "There's nothing to copy it from.",
            merge: &merge,
            keep_empty: true,
        };
        match self.copy_commits(&old, &oids, hints)? {
            Copied::Conflicts {
                position,
                oid,
                summary,
                files,
            } => Ok(PickedOnto::Conflicts {
                position,
                oid,
                summary,
                files,
            }),
            Copied::Done {
                tip,
                copied,
                skipped,
                ..
            } => {
                if tip != old {
                    let what = if copied == 1 {
                        "1 commit".to_owned()
                    } else {
                        format!("{copied} commits")
                    };
                    // Only if the branch is still where it was.
                    self.text(&[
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
    }

    /// Rebases `branch`, a local branch that isn't checked out or in use
    /// anywhere, onto `onto`, without switching to it. Like `git rebase onto
    /// branch`, its commits since `onto` (less any `onto` already has a copy
    /// of) are replayed there with their authors and messages, and the
    /// branch moves once at the end. Nothing moves if a commit would
    /// conflict, or if `onto` changed or undid something since it took a
    /// copy: the branch may be the only place that still has it. Hooks
    /// don't run.
    ///
    /// # Errors
    /// As [`Self::pick_onto`]; when `onto` isn't a commit; and when the
    /// branch has merges since `onto`, which this would flatten.
    pub fn rebase_elsewhere(&self, branch: &str, onto: &str) -> Result<RebasedElsewhere> {
        let (refname, old) = self.branch_to_move(branch, "Rebase it there instead.")?;
        if onto.starts_with('-') {
            return Err(Error::Refused(format!("{onto} isn't a commit.")));
        }
        let base = self.text(&["rev-parse", "--verify", &format!("{onto}^{{commit}}")])?;
        let merges = self.text(&["rev-list", "--count", "--merges", &format!("{base}..{old}")])?;
        if merges != "0" {
            return Err(Error::Refused(format!(
                "{branch} has merge commits, which rebasing here would flatten. Switch to it to rebase keeping them."
            )));
        }
        if self.is_ancestor(&base, &old) {
            return Ok(RebasedElsewhere::UpToDate);
        }
        let git = self.git();
        let shared = git.run_unchecked(
            &git.command(["merge-base", base.as_str(), old.as_str()])
                .cwd(self.root()),
        )?;
        if !shared.status.success() {
            return Err(Error::Refused(format!(
                "Switch to {branch} to rebase it, since it shares no history with {onto}."
            )));
        }
        // `=` marks a commit `onto` has a copy of, `>` one it lacks.
        let listed = self.text(&[
            "rev-list",
            "--reverse",
            "--topo-order",
            "--no-merges",
            "--right-only",
            "--cherry-mark",
            &format!("{base}...{old}"),
        ])?;
        let (mut copies, mut oids) = (Vec::new(), Vec::new());
        let mut left_out = 0;
        // What the branch's own commits changed so far.
        let mut touched = std::collections::HashSet::new();
        for line in listed.lines() {
            let oid = line.trim_start_matches(['=', '>', '+']).to_owned();
            // Empty commits all look like copies of each other.
            let copy = line.starts_with('=')
                && self.text(&["rev-parse", &format!("{oid}^{{tree}}")])?
                    != self.text(&["rev-parse", &format!("{oid}^^{{tree}}")])?;
            if copy {
                copies.push(oid.clone());
            }
            let changes = git
                .run(
                    &git.command([
                        "diff-tree",
                        "-r",
                        "-z",
                        "--root",
                        "--no-renames",
                        "--no-commit-id",
                        "--name-only",
                        oid.as_str(),
                    ])
                    .cwd(self.root()),
                )?
                .stdout;
            let mut files = changes
                .split(|&b| b == 0)
                .filter(|file| !file.is_empty())
                .map(<[u8]>::to_vec);
            // One that changes a file a commit of the branch's own did
            // before it is replayed in its place, and left out there if it
            // changes nothing: it may put back what that commit took away.
            if copy && !files.any(|file| touched.contains(&file)) {
                left_out += 1;
                continue;
            }
            if !copy {
                touched.extend(files);
            }
            oids.push(oid);
        }
        if let Some(changed) = self.changed_copy(&base, &copies)? {
            let summary =
                self.text(&["log", "-1", "--no-show-signature", "--format=%s", &changed])?;
            let onto = onto.trim_start_matches("refs/heads/");
            return Err(Error::Refused(format!(
                "{onto} has a copy of “{summary}” but may have changed or undone it since, so leaving it out could lose it. {branch} didn't change: switch to it and rebase there to choose."
            )));
        }
        let root =
            format!("Switch to {branch} to rebase it, since it shares no history with {onto}.");
        let hints = CopyHints {
            root: &root,
            merge: "",
            keep_empty: true,
        };
        match self.copy_commits(&base, &oids, hints)? {
            Copied::Conflicts {
                position,
                oid,
                summary,
                files,
            } => Ok(RebasedElsewhere::Conflicts {
                position,
                total: oids.len(),
                oid,
                summary,
                files,
            }),
            Copied::Done {
                tip,
                copied,
                skipped,
                pairs,
            } => {
                if tip != old {
                    self.text(&[
                        "update-ref",
                        "-m",
                        &format!("rebase (finish): {refname} onto {base}"),
                        &refname,
                        &tip,
                        &old,
                    ])?;
                    self.carry_notes_as_rebase(&pairs);
                }
                Ok(RebasedElsewhere::Done {
                    copied,
                    skipped: skipped + left_out,
                })
            }
        }
    }

    /// The first of `copies` (full ids, oldest first), commits `base` took
    /// copies of, whose change isn't all on `base` any more. Commits that
    /// follow each other are tried as one, since a later one can change the
    /// same lines again.
    fn changed_copy(&self, base: &str, copies: &[String]) -> Result<Option<String>> {
        let tree = self.text(&["rev-parse", &format!("{base}^{{tree}}")])?;
        let same = |first: &str, last: &str| -> Result<bool> {
            Ok(matches!(
                self.replay_run(self.git(), base, (first, last), None, None)?,
                Replayed::Tree(replayed) if replayed == tree
            ))
        };
        let mut rest = copies;
        while let Some(first) = rest.first() {
            let mut length = 1;
            while let Some(next) = rest.get(length)
                && self.text(&["rev-parse", &format!("{next}^")])? == rest[length - 1]
            {
                length += 1;
            }
            let (run, after) = rest.split_at(length);
            if !same(first, &run[length - 1])? {
                for copy in run {
                    if !same(copy, copy)? {
                        return Ok(Some(copy.clone()));
                    }
                }
            }
            rest = after;
        }
        Ok(None)
    }

    /// Git's output for `args`, trimmed.
    fn text(&self, args: &[&str]) -> Result<String> {
        let git = self.git();
        Ok(git
            .run(&git.command(args).cwd(self.root()))?
            .stdout_lossy()
            .trim()
            .to_owned())
    }

    /// Checks that `branch` is a local branch this can move without
    /// checking it out: new enough Git, a real branch, not symbolic, in use
    /// nowhere. `in_use` ends the refusal when it's checked out somewhere.
    /// Returns its ref name and tip.
    fn branch_to_move(&self, branch: &str, in_use: &str) -> Result<(String, String)> {
        let git = self.git();
        if git.version() < PICK_ONTO_SINCE {
            return Err(Error::Refused(
                "Changing a branch without checking it out needs Git 2.40 or later.".into(),
            ));
        }
        let refname = format!("refs/heads/{branch}");
        let run = |args: &[&str]| git.run(&git.command(args).cwd(self.root()));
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
                "{branch} stands for {}. Use that branch instead.",
                symbolic
                    .stdout_lossy()
                    .trim()
                    .trim_start_matches("refs/heads/")
            )));
        }
        if let Some(place) = self.branch_in_use(&refname)? {
            return Err(Error::Refused(format!("{branch} is {place}. {in_use}")));
        }
        let old = self.text(&["rev-parse", "--verify", &format!("{refname}^{{commit}}")])?;
        Ok((refname, old))
    }

    /// Copies the notes of rewritten commits, each with its new id, as `git
    /// rebase` does when `notes.rewriteRef` asks for it. Best effort: the
    /// rewrite is done.
    pub(crate) fn carry_notes_as_rebase(&self, pairs: &[(String, String)]) {
        use std::fmt::Write as _;
        let mut stdin = String::new();
        for (old, new) in pairs {
            let _ = writeln!(stdin, "{old} {new}");
        }
        if !stdin.is_empty() {
            let git = self.git();
            let _ = git.run(
                &git.command(["notes", "copy", "--for-rewrite=rebase", "--stdin"])
                    .cwd(self.root())
                    .stdin(stdin),
            );
        }
    }

    /// Copies `oids` (full ids, oldest first) onto `base`, each merged on
    /// with `merge-tree` and committed with `commit-tree`, keeping its
    /// author and message. Moves no ref.
    pub(crate) fn copy_commits(
        &self,
        base: &str,
        oids: &[String],
        hints: CopyHints<'_>,
    ) -> Result<Copied> {
        let git = self.git();
        let run = |args: &[&str]| git.run(&git.command(args).cwd(self.root()));
        let text = |args: &[&str]| self.text(args);
        let sign = text(&["config", "--type=bool", "--default=false", "commit.gpgSign"])? == "true";
        if sign && !oids.is_empty() {
            // Sign once before anything is copied, so a missing key fails
            // here and not as a failed copy. The probe is left dangling.
            run(&[
                "commit-tree",
                "-S",
                "-p",
                base,
                "-m",
                "probe",
                &format!("{base}^{{tree}}"),
            ])
            .map_err(|error| Error::Refused(format!("Git couldn't sign: {error}")))?;
        }
        let mut tip = base.to_owned();
        let (mut copied, mut skipped) = (0, 0);
        let mut pairs = Vec::new();
        for (index, oid) in oids.iter().enumerate() {
            let oid = oid.as_str();
            let parents = text(&["rev-list", "--parents", "-n", "1", oid])?;
            // Author and date as UTF-8, whatever the commit was stored in.
            let about = run(&[
                "log",
                "-1",
                "--encoding=UTF-8",
                "--date=raw",
                "--format=%an%x00%ae%x00%ad%x00%s",
                oid,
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
                        "“{summary}” is the first commit. {}",
                        hints.root
                    )));
                }
                _ => {
                    return Err(Error::Refused(format!(
                        "“{summary}” is a merge. {}",
                        hints.merge
                    )));
                }
            }
            let tree = match self.replay_commit(git, &tip, oid, None, None)? {
                Replayed::Tree(tree) => tree,
                Replayed::Conflicts(files) => {
                    return Ok(Copied::Conflicts {
                        position: index + 1,
                        oid: Oid::new(oid),
                        summary,
                        files,
                    });
                }
            };
            // A commit that changes nothing here is left out, as rebase and
            // cherry-pick do; one that changed nothing to begin with is kept
            // when the hints say so.
            if tree == text(&["rev-parse", &format!("{tip}^{{tree}}")])?
                && !(hints.keep_empty
                    && text(&["rev-parse", &format!("{oid}^{{tree}}")])?
                        == text(&["rev-parse", &format!("{oid}^^{{tree}}")])?)
            {
                skipped += 1;
                continue;
            }
            let raw = run(&["cat-file", "commit", oid])?.stdout;
            // Kept byte for byte, unless stored in another encoding:
            // then as UTF-8, as cherry-pick re-encodes it.
            let message = if legacy_encoding(&raw) {
                run(&["log", "-1", "--encoding=UTF-8", "--format=%B", oid])?.stdout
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
            pairs.push((oid.to_owned(), tip.clone()));
            copied += 1;
        }
        Ok(Copied::Done {
            tip,
            copied,
            skipped,
            pairs,
        })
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

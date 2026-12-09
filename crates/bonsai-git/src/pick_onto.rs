//! Copying commits onto a branch that isn't checked out, without switching
//! to it: each commit is merged onto the branch with `git merge-tree`,
//! committed with `git commit-tree`, and the branch moves once at the end.

use crate::{Error, GitVersion, Oid, Repository, Result};

/// The Git that copying onto another branch needs, for `merge-tree
/// --merge-base`.
pub const PICK_ONTO_SINCE: GitVersion = GitVersion::new(2, 40, 0);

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

/// A commit's author and message, as `git cat-file commit` has them.
struct Original {
    name: String,
    email: String,
    date: String,
    message: Vec<u8>,
}

fn parse_commit(raw: &[u8]) -> Option<Original> {
    let split = raw.windows(2).position(|w| w == b"\n\n");
    let (header, message) = match split {
        Some(at) => (&raw[..at], raw[at + 2..].to_vec()),
        None => (raw, Vec::new()),
    };
    let header = String::from_utf8_lossy(header);
    let author = header
        .lines()
        .find_map(|line| line.strip_prefix("author "))?;
    let (name, rest) = author.split_once(" <")?;
    let (email, date) = rest.split_once("> ")?;
    Some(Original {
        name: name.to_owned(),
        email: email.to_owned(),
        date: format!("@{date}"),
        message,
    })
}

impl Repository {
    /// Copies `commits` (oldest first) onto the end of `branch`, which
    /// must be a local branch checked out nowhere, keeping each one's
    /// author and message, like cherry-picking onto it would. Nothing
    /// moves unless every commit applies cleanly. Commits that would change
    /// nothing there are left out. Hooks don't run, as Git runs none for
    /// a branch that isn't checked out.
    ///
    /// # Errors
    /// When Git is older than 2.40, the branch is checked out, a commit is
    /// a merge or has no parent, signing fails, or the branch moved while
    /// copying.
    pub fn pick_onto(
        &self,
        branch: &str,
        commits: &[&str],
        record_origin: bool,
    ) -> Result<PickedOnto> {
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
        if self
            .worktrees()?
            .iter()
            .any(|worktree| worktree.branch.as_deref() == Some(branch))
        {
            return Err(Error::Refused(format!(
                "{branch} is checked out, so Bonsai would leave its files behind. Switch to it and cherry-pick there instead."
            )));
        }
        let sign = text(&["config", "--type=bool", "--default=false", "commit.gpgSign"])? == "true";
        let old = text(&["rev-parse", "--verify", &format!("{refname}^{{commit}}")])?;
        let mut tip = old.clone();
        let (mut copied, mut skipped) = (0, 0);
        for (index, commit) in commits.iter().enumerate() {
            if commit.starts_with('-') {
                return Err(Error::Refused(format!("{commit} isn't a commit.")));
            }
            let oid = text(&["rev-parse", "--verify", &format!("{commit}^{{commit}}")])?;
            let parents = text(&["rev-list", "--parents", "-n", "1", &oid])?;
            let summary = text(&["log", "-1", "--format=%s", &oid])?;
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
            let merge = git.run_unchecked(
                &git.command([
                    "merge-tree",
                    "--write-tree",
                    "-z",
                    "--name-only",
                    "--no-messages",
                    &format!("--merge-base={oid}^"),
                    &tip,
                    &oid,
                ])
                .env("GIT_NO_LAZY_FETCH", "1")
                .cwd(self.root()),
            )?;
            let fields: Vec<&[u8]> = merge.stdout.split(|&b| b == 0).collect();
            let tree = fields
                .first()
                .map(|tree| String::from_utf8_lossy(tree).trim().to_owned())
                .filter(|tree| tree.len() >= 40 && tree.chars().all(|c| c.is_ascii_hexdigit()));
            let tree = match (merge.status.code(), tree) {
                (Some(0), Some(tree)) => tree,
                (Some(1), Some(_)) => {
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
                    return Ok(PickedOnto::Conflicts {
                        position: index + 1,
                        oid: Oid::new(&oid),
                        summary,
                        files,
                    });
                }
                _ => {
                    return Err(Error::Failed {
                        record: Box::new(merge.record),
                    });
                }
            };
            if tree == text(&["rev-parse", &format!("{tip}^{{tree}}")])? {
                skipped += 1;
                continue;
            }
            let raw = run(&["cat-file", "commit", &oid])?.stdout;
            let original = parse_commit(&raw).ok_or_else(|| {
                Error::Refused(format!("Bonsai couldn't read who wrote “{summary}”."))
            })?;
            let mut message = original.message;
            if record_origin {
                while message.last() == Some(&b'\n') {
                    message.pop();
                }
                message.extend_from_slice(
                    format!("\n\n(cherry picked from commit {oid})\n").as_bytes(),
                );
            }
            let mut args = vec!["commit-tree", tree.as_str(), "-p", tip.as_str(), "-F", "-"];
            if sign {
                args.push("-S");
            }
            let made = git
                .run(
                    &git.command(args)
                        .stdin(message)
                        .env("GIT_AUTHOR_NAME", &original.name)
                        .env("GIT_AUTHOR_EMAIL", &original.email)
                        .env("GIT_AUTHOR_DATE", &original.date)
                        .cwd(self.root()),
                )
                .map_err(|error| match error {
                    Error::Failed { .. } if sign => {
                        Error::Refused(format!("Git couldn't sign the copy: {error}"))
                    }
                    other => other,
                })?;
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
    use super::parse_commit;

    #[test]
    fn reads_the_author_and_message() {
        let raw = b"tree abc\nparent def\nauthor A Person <a@x.org> 1700000000 +0100\ncommitter C <c@x> 1 +0000\n\nSubject\n\nBody\n";
        let original = parse_commit(raw).unwrap();
        assert_eq!(original.name, "A Person");
        assert_eq!(original.email, "a@x.org");
        assert_eq!(original.date, "@1700000000 +0100");
        assert_eq!(original.message, b"Subject\n\nBody\n");
    }
}

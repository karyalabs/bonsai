//! The rest of a paused interactive rebase: the commits still to apply,
//! read from and written back to Git's todo list, so they can be
//! reordered, dropped or folded together before continuing.

use std::{fmt::Write as _, path::PathBuf};

use crate::{Error, Oid, RebaseAction, RebaseStep, Repository, Result};

/// One line of the todo list: a commit step Bonsai can change, or anything
/// else (`exec`, `update-ref`, `break`, ...), kept as written.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Line {
    Step(usize),
    Other(String),
}

/// The remaining plan of a paused rebase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebasePlan {
    /// The commits still to apply, in order.
    pub steps: Vec<RebaseStep>,
    /// Whether the rebase has made a commit yet, so a first remaining step
    /// can squash or fix up into it. Before then, that would rewrite the
    /// commit the rebase started from.
    pub can_join_first: bool,
    /// The todo list as read, with commit lines pointing into `steps` as
    /// they were then.
    lines: Vec<Line>,
}

fn action(word: &str) -> Option<RebaseAction> {
    Some(match word {
        "p" | "pick" => RebaseAction::Pick,
        "r" | "reword" => RebaseAction::Reword,
        "e" | "edit" => RebaseAction::Edit,
        "s" | "squash" => RebaseAction::Squash,
        "f" | "fixup" => RebaseAction::Fixup,
        "d" | "drop" => RebaseAction::Drop,
        _ => return None,
    })
}

fn word(action: RebaseAction) -> &'static str {
    match action {
        RebaseAction::Pick => "pick",
        RebaseAction::Reword => "reword",
        RebaseAction::Edit => "edit",
        RebaseAction::Squash => "squash",
        RebaseAction::Fixup => "fixup",
        RebaseAction::Drop => "drop",
    }
}

/// Splits a todo line into its command, commit and the rest, for a plain
/// commit line (no options such as `fixup -C`).
fn commit_line(line: &str) -> Option<(RebaseAction, &str)> {
    let mut parts = line.split_whitespace();
    let action = action(parts.next()?)?;
    let oid = parts.next().filter(|oid| !oid.starts_with('-'))?;
    Some((action, oid))
}

impl RebasePlan {
    /// The todo list for `steps` (this plan's commits, reordered and with
    /// new actions), keeping every other line after the commit it followed.
    fn render(&self, steps: &[RebaseStep]) -> Result<String> {
        let mut leading = Vec::new();
        let mut after: Vec<(Oid, Vec<&str>)> = Vec::new();
        let mut current: Option<usize> = None;
        for line in &self.lines {
            match line {
                Line::Step(index) => {
                    current = Some(*index);
                    after.push((self.steps[*index].oid.clone(), Vec::new()));
                }
                Line::Other(text) => match current {
                    None => leading.push(text.as_str()),
                    Some(_) => {
                        if let Some((_, others)) = after.last_mut() {
                            others.push(text);
                        }
                    }
                },
            }
        }
        let mut out = String::new();
        for line in leading {
            out.push_str(line);
            out.push('\n');
        }
        for step in steps {
            let Some((_, others)) = after.iter().find(|(oid, _)| *oid == step.oid) else {
                return Err(Error::Refused(
                    "That commit isn't part of the paused rebase.".to_owned(),
                ));
            };
            let _ = writeln!(out, "{} {} {}", word(step.action), step.oid, step.summary());
            for line in others {
                out.push_str(line);
                out.push('\n');
            }
        }
        Ok(out)
    }
}

/// A commit line's action and commit, as written.
type CommitLine = (RebaseAction, String);

/// The todo list's lines, and its commit lines' actions and commits. Refuses
/// a plan whose lines are tied to particular commits in ways moving them
/// would break: merges kept with labels, `fixup -C`, and the commands
/// Bonsai adds to reword, re-author or re-date commits.
fn classify(text: &str) -> Result<(Vec<Line>, Vec<CommitLine>)> {
    let mut lines = Vec::new();
    let mut short = Vec::new();
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let command = trimmed.split_whitespace().next().unwrap_or_default();
        if matches!(command, "l" | "label" | "t" | "reset" | "m" | "merge") {
            return Err(Error::Refused(
                "This rebase keeps merges, so its steps can't be rearranged here.".to_owned(),
            ));
        }
        if (matches!(command, "x" | "exec") && trimmed.contains("bonsai-rebase"))
            || (action(command).is_some() && commit_line(trimmed).is_none())
        {
            return Err(Error::Refused(
                "This rebase changes messages or authors as it goes, so its steps can't be rearranged here.".to_owned(),
            ));
        }
        match commit_line(trimmed) {
            Some((action, oid)) => {
                lines.push(Line::Step(short.len()));
                short.push((action, oid.to_owned()));
            }
            None => lines.push(Line::Other(trimmed.to_owned())),
        }
    }
    if short.is_empty() {
        return Err(Error::Refused(
            "The paused rebase has no commits left to apply.".to_owned(),
        ));
    }
    Ok((lines, short))
}

impl Repository {
    /// Whether a paused rebase has steps [`Self::rebase_plan`] can change,
    /// from its todo list alone (no Git commands), to offer the change.
    #[must_use]
    pub fn rebase_has_plan(&self) -> bool {
        std::fs::read_to_string(self.todo_path()).is_ok_and(|text| classify(&text).is_ok())
    }

    fn todo_path(&self) -> PathBuf {
        self.git_dir().join("rebase-merge").join("git-rebase-todo")
    }

    /// The commits a paused interactive rebase has still to apply.
    ///
    /// # Errors
    /// When no interactive rebase is paused, its plan keeps merges (whose
    /// labels tie commits in place), or Git fails.
    pub fn rebase_plan(&self) -> Result<RebasePlan> {
        let path = self.todo_path();
        let text = std::fs::read_to_string(&path)
            .map_err(|_| Error::Refused("No paused rebase has steps left to change.".to_owned()))?;
        let (lines, short) = classify(&text)?;
        let git = self.git();
        let mut args = vec![
            "log".to_owned(),
            "--no-walk=unsorted".to_owned(),
            "--format=%H%x1f%an <%ae>%x1f%ai%x1f%B%x1e".to_owned(),
        ];
        args.extend(short.iter().map(|(_, oid)| oid.clone()));
        args.push("--".to_owned());
        let output = git.run(&git.command(args).cwd(self.root()))?.stdout_lossy();
        let records: Vec<&str> = output
            .split('\u{1e}')
            .map(|r| r.trim_start_matches('\n'))
            .filter(|r| !r.is_empty())
            .collect();
        if records.len() != short.len() {
            // The same commit twice, or one Git can't read: leave it alone.
            return Err(Error::Refused(
                "This rebase's steps can't be read, so they can't be changed here.".to_owned(),
            ));
        }
        let mut steps = Vec::with_capacity(short.len());
        for ((action, _), record) in short.into_iter().zip(records) {
            let mut fields = record.splitn(4, '\u{1f}');
            let (Some(oid), Some(author), Some(date), Some(message)) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                return Err(Error::Refused(
                    "This rebase's steps can't be read, so they can't be changed here.".to_owned(),
                ));
            };
            steps.push(RebaseStep {
                action,
                oid: Oid::new(oid),
                message: message.trim_end().to_owned(),
                new_message: None,
                author: author.to_owned(),
                new_author: None,
                date: date.to_owned(),
                new_date: None,
            });
        }
        if steps
            .iter()
            .enumerate()
            .any(|(i, s)| steps[..i].iter().any(|t| t.oid == s.oid))
        {
            return Err(Error::Refused(
                "This rebase applies a commit twice, so its steps can't be changed here."
                    .to_owned(),
            ));
        }
        let onto = std::fs::read_to_string(self.git_dir().join("rebase-merge").join("onto"))
            .map_or_default(|text| text.trim().to_owned());
        let head = git
            .run(&git.command(["rev-parse", "HEAD"]).cwd(self.root()))?
            .stdout_lossy()
            .trim()
            .to_owned();
        Ok(RebasePlan {
            steps,
            can_join_first: !onto.is_empty() && head != onto,
            lines,
        })
    }

    /// Writes `steps` (the plan's own commits, in a new order or with new
    /// actions) back as the paused rebase's todo list. New messages,
    /// authors and dates aren't carried over: change those once the rebase
    /// is done.
    ///
    /// # Errors
    /// When the rebase has moved on since `plan` was read, `steps` aren't
    /// the plan's commits, or the file can't be written.
    pub fn set_rebase_plan(&self, plan: &RebasePlan, steps: &[RebaseStep]) -> Result<()> {
        let now = self.rebase_plan()?;
        if now.lines != plan.lines
            || now
                .steps
                .iter()
                .map(|s| (&s.oid, s.action))
                .ne(plan.steps.iter().map(|s| (&s.oid, s.action)))
        {
            return Err(Error::Refused(
                "The rebase moved on since its steps were read. Open them again.".to_owned(),
            ));
        }
        if !now.can_join_first
            && steps
                .iter()
                .find(|s| s.action != RebaseAction::Drop)
                .is_some_and(|s| s.action.joins())
        {
            return Err(Error::Refused(
                "The first commit left has no commit of this rebase to fold into. Pick it, or move it down.".to_owned(),
            ));
        }
        let mut ours: Vec<&Oid> = steps.iter().map(|s| &s.oid).collect();
        let mut theirs: Vec<&Oid> = plan.steps.iter().map(|s| &s.oid).collect();
        ours.sort();
        theirs.sort();
        if ours != theirs {
            return Err(Error::Refused(
                "The steps don't match the paused rebase.".to_owned(),
            ));
        }
        let text = plan.render(steps)?;
        let path = self.todo_path();
        let temporary = path.with_extension("bonsai");
        let io = |source| Error::Io {
            path: path.clone(),
            source,
        };
        std::fs::write(&temporary, text).map_err(io)?;
        std::fs::rename(&temporary, &path).map_err(io)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(oid: &str, action: RebaseAction) -> RebaseStep {
        RebaseStep {
            action,
            oid: Oid::new(oid),
            message: format!("Subject {oid}"),
            new_message: None,
            author: String::new(),
            new_author: None,
            date: String::new(),
            new_date: None,
        }
    }

    #[test]
    fn keeps_other_lines_after_the_commit_they_followed() {
        let plan = RebasePlan {
            can_join_first: true,
            steps: vec![
                step("aaa", RebaseAction::Pick),
                step("bbb", RebaseAction::Pick),
            ],
            lines: vec![
                Line::Other("exec make".into()),
                Line::Step(0),
                Line::Other("update-ref refs/heads/a".into()),
                Line::Step(1),
                Line::Other("exec make test".into()),
            ],
        };
        let reordered = [
            step("bbb", RebaseAction::Fixup),
            step("aaa", RebaseAction::Drop),
        ];
        assert_eq!(
            plan.render(&reordered).unwrap(),
            "exec make\nfixup bbb Subject bbb\nexec make test\ndrop aaa Subject aaa\nupdate-ref refs/heads/a\n"
        );
    }

    #[test]
    fn refuses_plans_tied_to_their_commits() {
        assert!(classify("pick a1 x\nlabel onto\n").is_err());
        assert!(classify("pick a1 x\nfixup -C b2 y\n").is_err());
        assert!(
            classify("pick a1 x\nexec test HEAD = $(cat /r/.git/bonsai-rebase/head-0)\n").is_err()
        );
        assert!(classify("noop\n").is_err());
        assert!(classify("pick a1 x\nexec make\nupdate-ref refs/heads/b\n").is_ok());
    }

    #[test]
    fn reads_commit_lines_but_not_options() {
        assert_eq!(
            commit_line("pick 1a2b Subject"),
            Some((RebaseAction::Pick, "1a2b"))
        );
        assert_eq!(commit_line("f 1a2b"), Some((RebaseAction::Fixup, "1a2b")));
        assert_eq!(commit_line("fixup -C 1a2b Subject"), None);
        assert_eq!(commit_line("exec make"), None);
    }
}

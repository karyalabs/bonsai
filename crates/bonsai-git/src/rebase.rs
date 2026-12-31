//! Interactive rebase: rewriting a run of commits by reordering, rewording,
//! squashing or dropping them (CONTEXT.md: Operation in progress).

use std::{ffi::OsString, fmt::Write as _, path::Path};

use crate::{Error, Integration, Oid, Repository, Result, comment_char::with_comment_char};

/// What happens to one commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RebaseAction {
    /// Keep it as it is.
    Pick,
    /// Keep it with a new message.
    Reword,
    /// Combine it with the commit before, keeping both messages.
    Squash,
    /// Combine it with the commit before, keeping only that one's message.
    Fixup,
    /// Leave it out.
    Drop,
    /// Stop after applying it, with the rebase in progress, to change it
    /// by hand (Split Commit uses this).
    Edit,
}

impl RebaseAction {
    /// Folds into the commit before it.
    #[must_use]
    pub fn joins(self) -> bool {
        matches!(self, Self::Squash | Self::Fixup)
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Pick => "Pick",
            Self::Reword => "Reword",
            Self::Squash => "Squash",
            Self::Fixup => "Fixup",
            Self::Drop => "Drop",
            Self::Edit => "Edit",
        }
    }
}

/// One commit of an interactive rebase, in the order it will be applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebaseStep {
    pub action: RebaseAction,
    pub oid: Oid,
    /// The commit's full message as it is now.
    pub message: String,
    /// A new message: for [`RebaseAction::Reword`], or for the commit a
    /// group of squashes ends as (set on any step of the group).
    pub new_message: Option<String>,
    /// The commit's author as `Name <email>`.
    pub author: String,
    /// A new author, as `Name <email>`, for a kept (not folded) commit.
    pub new_author: Option<String>,
    /// When the commit was written, as `YYYY-MM-DD HH:MM:SS +ZZZZ`.
    pub date: String,
    /// A new date for a kept commit, in a form [`is_commit_date`] takes.
    /// It sets both the author and the committer date, as the commit
    /// then reads as made at that time everywhere.
    pub new_date: Option<String>,
}

impl RebaseStep {
    #[must_use]
    pub fn summary(&self) -> &str {
        self.message.lines().next().unwrap_or_default()
    }
}

/// Whether `text` is a date Git reads the same everywhere:
/// `YYYY-MM-DD HH:MM`, optional `:SS`, then an optional zone such as
/// `+0100`, `-05:00` or `Z` (none means this Mac's zone). A `T` may stand
/// for the space, as in ISO 8601. The day must exist, and the year be
/// from 1971 to 2099, which Git can store.
#[must_use]
pub fn is_commit_date(text: &str) -> bool {
    fn number(text: &str, digits: usize, max: u32) -> bool {
        text.len() == digits
            && text.bytes().all(|b| b.is_ascii_digit())
            && text.parse::<u32>().is_ok_and(|n| n <= max)
    }
    let text = text.trim();
    let Some((day, rest)) = text.split_once([' ', 'T']) else {
        return false;
    };
    let mut parts = day.split('-');
    let (Some(year), Some(month), Some(date), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    // Git's dates run from after the epoch (in any zone) to 2099.
    if !number(year, 4, 2099) || year < "1971" || !number(month, 2, 12) || month == "00" {
        return false;
    }
    let (Ok(y), Ok(m)) = (year.parse::<u32>(), month.parse::<u32>()) else {
        return false;
    };
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days = match m {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    // Git rolls 30 February over into March rather than refusing it.
    if !number(date, 2, days) || date == "00" {
        return false;
    }
    let rest = rest.trim_start();
    let (time, zone) = match rest.find(['+', '-', 'Z', ' ']) {
        Some(at) => (&rest[..at], rest[at..].trim_start()),
        None => (rest, ""),
    };
    let mut clock = time.split(':');
    let (Some(hour), Some(minute), second, None) =
        (clock.next(), clock.next(), clock.next(), clock.next())
    else {
        return false;
    };
    if !number(hour, 2, 23) || !number(minute, 2, 59) || second.is_some_and(|s| !number(s, 2, 59)) {
        return false;
    }
    if zone.is_empty() || zone == "Z" {
        return true;
    }
    let Some(offset) = zone.strip_prefix(['+', '-']) else {
        return false;
    };
    let (hours, minutes) = match offset.split_once(':') {
        Some(parts) => parts,
        None if offset.len() == 4 => offset.split_at(2),
        None => return false,
    };
    number(hours, 2, 14) && number(minutes, 2, 59)
}

/// Lines up `fixup! …` and `squash! …` commits under the commits they
/// name, as `git rebase --autosquash` does: each moves to just after its
/// target (after any earlier ones for the same target) and becomes a Fixup
/// or a Squash. A target is named by its summary or a hash prefix. Returns
/// A name no other scratch file of this or another Bonsai has.
pub(crate) fn scratch_name(prefix: &str) -> String {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    format!(
        "{prefix}-{}-{}-{nanos}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

/// The header lines of each file in a patch: those before its first hunk.
fn patch_header_lines(patch: &str) -> impl Iterator<Item = &str> {
    let mut header = false;
    patch.lines().filter(move |line| {
        if line.starts_with("diff --git ") {
            header = true;
        } else if line.starts_with("@@") {
            header = false;
        }
        header
    })
}

/// `patch` with each file's header made a plain edit of the file under its
/// new name: no rename, copy, mode or new-file lines, so applying it
/// touches only the lines.
fn plain_headers(patch: &str) -> String {
    let mut out = String::with_capacity(patch.len());
    let mut header: Vec<&str> = Vec::new();
    let mut in_header = false;
    let flush = |header: &mut Vec<&str>, out: &mut String| {
        let new = header
            .iter()
            .find_map(|line| line.strip_prefix("+++ "))
            .filter(|name| *name != "/dev/null");
        if let Some(new) = new {
            let old = if let Some(rest) = new.strip_prefix("\"b/") {
                format!("\"a/{rest}")
            } else if let Some(rest) = new.strip_prefix("b/") {
                format!("a/{rest}")
            } else {
                new.to_owned()
            };
            let _ = write!(out, "diff --git {old} {new}\n--- {old}\n+++ {new}\n");
        } else {
            for line in header.iter() {
                out.push_str(line);
                out.push('\n');
            }
        }
        header.clear();
    };
    for line in patch.lines() {
        if line.starts_with("diff --git ") {
            if in_header {
                flush(&mut header, &mut out);
            }
            in_header = true;
            header.push(line);
            continue;
        }
        if in_header {
            if line.starts_with("@@") {
                flush(&mut header, &mut out);
                in_header = false;
            } else {
                header.push(line);
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    if in_header {
        flush(&mut header, &mut out);
    }
    out
}

/// how many commits were lined up.
pub fn autosquash(steps: &mut Vec<RebaseStep>) -> usize {
    /// The action and the target text of a `fixup!`, `amend!` or
    /// `squash!` summary, looking through repeats such as `fixup! fixup! x`.
    /// An `amend!` folds in like a fixup and also replaces the message.
    fn parse(summary: &str) -> Option<(RebaseAction, &str)> {
        let (action, mut rest) = if let Some(rest) = summary
            .strip_prefix("fixup! ")
            .or_else(|| summary.strip_prefix("amend! "))
        {
            (RebaseAction::Fixup, rest)
        } else {
            (RebaseAction::Squash, summary.strip_prefix("squash! ")?)
        };
        while let Some(inner) = rest
            .strip_prefix("fixup! ")
            .or_else(|| rest.strip_prefix("amend! "))
            .or_else(|| rest.strip_prefix("squash! "))
        {
            rest = inner;
        }
        Some((action, rest))
    }
    let mut moved = 0;
    let mut index = 0;
    while index < steps.len() {
        let Some((action, target)) = parse(steps[index].summary()) else {
            index += 1;
            continue;
        };
        let found = steps[..index].iter().position(|step| {
            parse(step.summary()).is_none()
                && (step.summary() == target
                    || (target.len() >= 4 && step.oid.as_str().starts_with(target)))
        });
        let Some(found) = found else {
            index += 1;
            continue;
        };
        // After the target and the fixups already lined up under it.
        let mut place = found + 1;
        while place < index && steps[place].action.joins() {
            place += 1;
        }
        if place != index || steps[index].action != action {
            moved += 1;
        }
        let mut step = steps.remove(index);
        step.action = action;
        if step.new_message.is_none() {
            step.new_message = amended_message(&step.message);
        }
        steps.insert(place, step);
        index += 1;
    }
    moved
}

/// The message an `amend!` commit gives the commit it amends: what
/// follows its `amend! …` line, as `git commit --fixup=amend:` writes it.
/// `None` for any other commit, or an `amend!` with nothing after it.
#[must_use]
pub fn amended_message(message: &str) -> Option<String> {
    let (summary, rest) = message.split_once('\n')?;
    if !summary.starts_with("amend! ") {
        return None;
    }
    let rest = rest.trim();
    (!rest.is_empty()).then(|| rest.to_owned())
}

/// The commits after `base` (`None`: all of them) up to HEAD, as Git
/// names them.
fn range_of(base: Option<&str>) -> String {
    base.map_or_else(|| "HEAD".to_owned(), |base| format!("{base}..HEAD"))
}

/// Single-quotes `value` for the shell Git runs `exec` lines and editors in.
fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Amends waiting for a kept commit's group to complete.
#[derive(Default)]
struct Pending {
    /// The kept commit's step.
    index: usize,
    /// The file holding its new message.
    message: Option<String>,
    date: Option<String>,
}

/// Writes the todo list Git follows for `steps`, with message files in
/// `dir`. Rewording is an `exec` that amends the commit, run once the
/// commit's squashes are folded in, so no editor is ever needed.
///
/// # Errors
/// When the first kept commit would fold into a commit outside the rebase,
/// or the message files can't be written.
pub fn rebase_todo(git: &Path, steps: &[RebaseStep], dir: &Path) -> Result<String> {
    rebase_todo_running(git, steps, dir, None)
}

/// [`rebase_todo`], running the shell command `run` once each kept commit
/// is complete (its squashes folded in and its message and author set), so
/// a failing command stops the rebase at the commit it failed on.
///
/// # Errors
/// As [`rebase_todo`], and when `run` spans more than one line.
pub fn rebase_todo_running(
    git: &Path,
    steps: &[RebaseStep],
    dir: &Path,
    run: Option<&str>,
) -> Result<String> {
    rebase_todo_full(git, steps, dir, run, &[], true)
}

/// The todo line that runs `run` after a commit, with the variables Git
/// exports to exec lines unset: a command that runs Git in another
/// repository, as test suites with Git fixtures do, would otherwise write
/// into this one (`GIT_DIR` in a linked worktree), or run with the settings
/// Bonsai gives this rebase alone.
fn test_line(run: &str) -> String {
    format!(
        "exec unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_PREFIX GIT_EDITOR \
         GIT_SEQUENCE_EDITOR GIT_REFLOG_ACTION GIT_CONFIG_PARAMETERS; {run}\n"
    )
}

/// [`rebase_todo_running`], also moving each of `refs` (an object name and
/// a branch's full ref name pointing at it) along with the commit it
/// points at, as `rebase --update-refs` does: an `update-ref` line once
/// that commit's group (it and the commits folded into it) is complete.
/// A branch follows its commit when commits are reordered. A branch on a
/// dropped commit moves to the kept commit before it, or, with
/// `from_base`, to the base when no kept commit comes before.
///
/// # Errors
/// As [`rebase_todo_running`].
pub fn rebase_todo_full(
    git: &Path,
    steps: &[RebaseStep],
    dir: &Path,
    run: Option<&str>,
    refs: &[(String, String)],
    from_base: bool,
) -> Result<String> {
    let mut group_refs: Vec<&str> = Vec::new();
    let refs_at = |oid: &Oid| -> Vec<&str> {
        refs.iter()
            .filter(|(at, _)| at == oid.as_str())
            .map(|(_, name)| name.as_str())
            .collect()
    };
    // Branches on commits dropped before the first kept one move to the
    // base, which HEAD is when the todo starts.
    let mut leading_refs: Vec<&str> = Vec::new();
    let update_refs = |todo: &mut String, group_refs: &mut Vec<&str>| {
        for name in group_refs.drain(..) {
            let _ = writeln!(todo, "update-ref {name}");
        }
    };
    let run = run.map(str::trim).filter(|run| !run.is_empty());
    if run.is_some_and(|run| run.chars().any(char::is_control)) {
        return Err(Error::Refused(
            "The command to run must fit on one line.".to_owned(),
        ));
    }
    if run.is_some_and(|run| run.starts_with('#')) {
        return Err(Error::Refused(
            "The command to run starts with #, so the shell would skip it.".to_owned(),
        ));
    }
    let test = |todo: &mut String| {
        if let Some(run) = run {
            todo.push_str(&test_line(run));
        }
    };
    let io = |source| Error::Io {
        path: dir.to_path_buf(),
        source,
    };
    let mut todo = String::new();
    let git_path = quote(&git.to_string_lossy());
    // An amend runs only when its pick made a commit: one skipped after a
    // conflict, or one that ended up empty, leaves HEAD where it was before
    // the pick, and amending then would rewrite the commit before it.
    let unless_unchanged = |index: usize| {
        format!(
            "test \"$({git_path} rev-parse HEAD)\" = \"$(cat {})\" || ",
            quote(&dir.join(format!("head-{index}")).to_string_lossy())
        )
    };
    // What to amend once a kept commit's group (it and the commits folded
    // into it) is complete: a new message, then a new date. The date goes
    // last, as every amend before it would stamp the committer date anew.
    let mut pending = Pending::default();
    let mut started = false;
    let mut group_start = 0;
    let flush = |todo: &mut String, pending: &mut Pending| {
        let Pending {
            index,
            message,
            date,
        } = std::mem::take(pending);
        if let Some(file) = message {
            let _ = writeln!(
                todo,
                "exec {}{git_path} commit --amend --allow-empty --no-verify --cleanup=whitespace -q -F {}",
                unless_unchanged(index),
                quote(&file)
            );
        }
        if let Some(date) = date {
            let date = quote(&date);
            let _ = writeln!(
                todo,
                "exec {}GIT_COMMITTER_DATE={date} {git_path} -c core.hooksPath=/dev/null commit --amend --allow-empty --no-verify --no-edit --cleanup=verbatim -q --date={date}",
                unless_unchanged(index),
            );
        }
    };
    for (index, step) in steps.iter().enumerate() {
        if step.action == RebaseAction::Drop {
            let _ = writeln!(todo, "drop {}", step.oid);
            if started {
                group_refs.extend(refs_at(&step.oid));
            } else if from_base {
                leading_refs.extend(refs_at(&step.oid));
            }
            continue;
        }
        if step.action.joins() {
            if !started {
                return Err(Error::Refused(format!(
                    "\u{201c}{}\u{201d} can't be squashed: no kept commit comes before it.",
                    step.summary()
                )));
            }
        } else {
            flush(&mut todo, &mut pending);
            update_refs(&mut todo, &mut group_refs);
            if started {
                test(&mut todo);
            }
        }
        started = true;
        group_refs.extend(refs_at(&step.oid));
        let word = if step.action.joins() {
            if step.action == RebaseAction::Squash {
                "squash"
            } else {
                "fixup"
            }
        } else if step.action == RebaseAction::Edit {
            "edit"
        } else {
            "pick"
        };
        let author = step.new_author.as_deref().filter(|_| !step.action.joins());
        if author.is_some_and(|author| author.chars().any(char::is_control)) {
            return Err(Error::Refused(format!(
                "The new author of \u{201c}{}\u{201d} has a line break or control character.",
                step.summary()
            )));
        }
        let date = step.new_date.as_deref().filter(|_| !step.action.joins());
        if date.is_some_and(|date| !is_commit_date(date)) {
            return Err(Error::Refused(format!(
                "The new date of \u{201c}{}\u{201d} isn't a date like 2026-12-09 14:30 +0100.",
                step.summary()
            )));
        }
        let rewrites_group = || {
            steps[index + 1..]
                .iter()
                .filter(|later| later.action != RebaseAction::Drop)
                .take_while(|later| later.action.joins())
                .chain(std::iter::once(step))
                .any(|member| member.new_message.is_some())
        };
        if !step.action.joins() {
            group_start = index;
        }
        if !step.action.joins() && (author.is_some() || date.is_some() || rewrites_group()) {
            let _ = writeln!(
                todo,
                "exec {git_path} rev-parse HEAD > {}",
                quote(&dir.join(format!("head-{index}")).to_string_lossy())
            );
        }
        let _ = writeln!(todo, "{word} {}", step.oid);
        if let Some(author) = author {
            let _ = writeln!(
                todo,
                "exec {}{git_path} -c core.hooksPath=/dev/null commit --amend --allow-empty --no-verify --no-edit --cleanup=verbatim -q --author={}",
                unless_unchanged(index),
                quote(author)
            );
        }
        if let Some(date) = date {
            pending.index = group_start;
            pending.date = Some(date.trim().to_owned());
        }
        // A message typed for the kept commit wins over an amend! under it.
        let typed = step.action.joins() && steps[group_start].new_message.is_some();
        if let Some(message) = step.new_message.as_ref().filter(|_| !typed) {
            let file = dir.join(format!("message-{index}"));
            std::fs::write(&file, message).map_err(io)?;
            pending.index = group_start;
            pending.message = Some(file.to_string_lossy().into_owned());
        }
    }
    flush(&mut todo, &mut pending);
    update_refs(&mut todo, &mut group_refs);
    if started {
        test(&mut todo);
    }
    let mut leading = String::new();
    update_refs(&mut leading, &mut leading_refs);
    Ok(leading + &todo)
}

impl Repository {
    /// The commits after `base` up to HEAD, oldest first, as a plan that
    /// keeps every one. `None` starts from the first commit.
    ///
    /// # Errors
    /// When Git fails, or the run contains a merge, which an interactive
    /// rebase would flatten.
    pub fn rebase_steps(&self, base: Option<&str>) -> Result<Vec<RebaseStep>> {
        self.rebase_steps_in(base, false).map(|(steps, _)| steps)
    }

    /// Like [`Self::rebase_steps`], but a range with merges is fine: the
    /// steps are its other commits, and the flag says merges are kept as
    /// they are, with how many there are. Then [`Self::rebase_interactive`] keeps them, and the
    /// commits can be reworded, re-authored, re-dated or dropped, though
    /// not moved or folded together.
    ///
    /// # Errors
    /// When Git fails.
    pub fn rebase_steps_across_merges(
        &self,
        base: Option<&str>,
    ) -> Result<(Vec<RebaseStep>, usize)> {
        self.rebase_steps_in(base, true)
    }

    /// Whether the commits after `base` (`None`: all of them) up to HEAD
    /// include a merge.
    ///
    /// # Errors
    /// When Git fails.
    pub fn range_has_merges(&self, base: Option<&str>) -> Result<bool> {
        let range = base.map_or_else(|| "HEAD".to_owned(), |base| format!("{base}..HEAD"));
        let output = self.git().run(
            &self
                .git()
                .command(["rev-list", "--min-parents=2", "--count", range.as_str()])
                .cwd(self.root()),
        )?;
        Ok(output.stdout_lossy().trim() != "0")
    }

    /// Who new commits here are by, as `Name <email>`: what Git would
    /// write as the author, from `user.name`, `user.email` and the
    /// environment.
    ///
    /// # Errors
    /// When Git has no name or email to use.
    pub fn author_identity(&self) -> Result<String> {
        let output = self.git().run(
            &self
                .git()
                .command(["var", "GIT_AUTHOR_IDENT"])
                .cwd(self.root()),
        )?;
        let ident = output.stdout_lossy();
        // `Name <email> 1733750000 +0100`
        let end = ident.rfind('>').ok_or_else(|| {
            Error::Refused("Git has no name and email for new commits here.".to_owned())
        })?;
        Ok(ident[..=end].trim().to_owned())
    }

    fn rebase_steps_in(
        &self,
        base: Option<&str>,
        across_merges: bool,
    ) -> Result<(Vec<RebaseStep>, usize)> {
        let range = base.map_or_else(|| "HEAD".to_owned(), |base| format!("{base}..HEAD"));
        let output = self.git().run(
            &self
                .git()
                .command([
                    "log",
                    "--reverse",
                    "--topo-order",
                    "--format=%H%x1f%P%x1f%an <%ae>%x1f%ai%x1f%B%x1e",
                    range.as_str(),
                ])
                .cwd(self.root()),
        )?;
        let text = output.stdout_lossy();
        let mut steps = Vec::new();
        let mut merges = 0;
        for record in text.split('\u{1e}') {
            let record = record.trim_start_matches('\n');
            let mut fields = record.splitn(5, '\u{1f}');
            let (Some(oid), Some(parents), Some(author), Some(date), Some(message)) = (
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
            ) else {
                continue;
            };
            if parents.split(' ').filter(|p| !p.is_empty()).count() > 1 {
                if across_merges {
                    merges += 1;
                    continue;
                }
                return Err(Error::Refused(
                    "These commits include a merge. Editing them would flatten it, so pick a commit after the merge."
                        .to_owned(),
                ));
            }
            steps.push(RebaseStep {
                action: RebaseAction::Pick,
                oid: Oid::new(oid),
                message: message.trim_end().to_owned(),
                new_message: None,
                author: author.to_owned(),
                new_author: None,
                date: date.to_owned(),
                new_date: None,
            });
        }
        Ok((steps, merges))
    }

    /// Rewrites the commits after `base` (`None`: from the first commit) as
    /// `steps` says, in their order. Uncommitted changes are stashed and
    /// put back. A stop with conflicts leaves the rebase in progress.
    ///
    /// # Errors
    /// When the plan is invalid or Git fails.
    pub fn rebase_interactive(
        &self,
        base: Option<&str>,
        steps: &[RebaseStep],
    ) -> Result<Integration> {
        self.rebase_interactive_as(base, steps, None, None)
    }

    /// [`Self::rebase_interactive`], running the shell command `run` after
    /// each kept commit. Commits nothing else changes keep their hashes, so
    /// with no other edits this only tests them. A failing command stops the
    /// rebase at that commit, to look into before continuing or aborting.
    ///
    /// # Errors
    /// As [`Self::rebase_interactive`]; [`Error::Refused`] naming the commit
    /// when `run` fails on one.
    pub fn rebase_interactive_running(
        &self,
        base: Option<&str>,
        steps: &[RebaseStep],
        run: Option<&str>,
    ) -> Result<Integration> {
        let result = self.rebase_interactive_as(base, steps, None, run);
        let (Err(Error::Failed { record }), Some(run)) = (&result, run) else {
            return result;
        };
        if self.in_progress() != Some(crate::InProgress::Rebase) {
            return result;
        }
        let run = run.trim();
        let commit = self
            .git()
            .run(
                &self
                    .git()
                    .command(["log", "-1", "--format=%h \u{201c}%s\u{201d}", "HEAD"])
                    .cwd(self.root()),
            )
            .map_or_default(|output| output.stdout_lossy().trim().to_owned());
        let stderr = &record.stderr;
        let output = format!("{}\n{}", record.stdout, stderr);
        let tail: Vec<&str> = output
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter(|line| !line.starts_with("hint:") && !line.contains("git rebase --continue"))
            .collect();
        let tail = tail[tail.len().saturating_sub(12)..].join("\n");
        let message = if stderr.contains("left changes to the index and/or the working tree") {
            format!(
                "\u{201c}{run}\u{201d} passed on {commit} but changed files, so the rebase stopped \
                 there. Discard those changes and Continue, or Abort to put everything back."
            )
        } else if stderr.contains("execution failed:") && stderr.contains(run) {
            let missing = if stderr.contains("command not found") || stderr.contains("not found") {
                " Bonsai couldn't find the command; try its full path."
            } else {
                ""
            };
            format!(
                "\u{201c}{run}\u{201d} failed on {commit}. The rebase stopped there so you can look \
                 into it: Continue goes on with the rest, Abort puts everything back.{missing}\n\n{tail}"
            )
        } else {
            return result;
        };
        Err(Error::Refused(message))
    }

    /// Whether a rebase that keeps merges stopped while making a merge
    /// again. Skipping there would drop the merge and everything it
    /// brought in.
    #[must_use]
    pub fn rebase_stopped_at_merge(&self) -> bool {
        self.git_dir().join("rebase-merge").is_dir() && self.git_dir().join("MERGE_HEAD").exists()
    }

    /// Whether a rebase stopped after a command it runs between commits
    /// failed or changed files, rather than at a conflict.
    #[must_use]
    pub fn rebase_stopped_on_command(&self) -> bool {
        std::fs::read_to_string(self.git_dir().join("rebase-merge").join("done"))
            .ok()
            .and_then(|done| {
                done.lines()
                    .rev()
                    .find(|line| !line.trim().is_empty())
                    .map(|line| line.starts_with("exec ") || line.starts_with("x "))
            })
            .unwrap_or(false)
    }

    /// [`Self::rebase_interactive`], naming `reflog_action` in the reflog.
    fn rebase_interactive_as(
        &self,
        base: Option<&str>,
        steps: &[RebaseStep],
        reflog_action: Option<&str>,
        run: Option<&str>,
    ) -> Result<Integration> {
        if steps.iter().all(|s| s.action == RebaseAction::Drop) && base.is_none() {
            return Err(Error::Refused(
                "A branch needs at least one commit; keep one.".to_owned(),
            ));
        }
        let dir = self.git_dir().join("bonsai-rebase");
        let io = |source| Error::Io {
            path: dir.clone(),
            source,
        };
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(io)?;
        if self.range_has_merges(base)? {
            return self.edit_commits_keeping_merges(base, steps, &dir, reflog_action, run);
        }
        let refs = self.stacked_branches(steps)?;
        let todo = rebase_todo_full(
            self.git().program(),
            steps,
            &dir,
            run,
            &refs,
            base.is_some(),
        )?;
        let todo_file = dir.join("todo");
        std::fs::write(&todo_file, todo).map_err(io)?;
        let mut args: Vec<OsString> = vec!["rebase".into(), "-i".into(), "--autostash".into()];
        match base {
            Some(base) => args.push(base.into()),
            None => args.push("--root".into()),
        }
        self.integrate_with(
            with_comment_char(args, self.rebase_comment_char(&[&range_of(base)])),
            &format!("cp {}", quote(&todo_file.to_string_lossy())),
            reflog_action,
        )
    }

    /// [`Self::rebase_interactive_as`] for a range with merges: Git plans
    /// the rebase with `--rebase-merges`, so every merge is made again as
    /// it was, and each commit's line in that plan is swapped for what
    /// `steps` says to do with it. Commits keep their order, so a step
    /// can't move or fold into another. Branches on the commits follow
    /// when `rebase.updateRefs` asks Git to, as Git plans that itself.
    fn edit_commits_keeping_merges(
        &self,
        base: Option<&str>,
        steps: &[RebaseStep],
        dir: &Path,
        reflog_action: Option<&str>,
        run: Option<&str>,
    ) -> Result<Integration> {
        let io = |source| Error::Io {
            path: dir.to_path_buf(),
            source,
        };
        let (original, _) = self.rebase_steps_in(base, true)?;
        if steps
            .iter()
            .map(|s| &s.oid)
            .ne(original.iter().map(|s| &s.oid))
        {
            return Err(Error::Refused(
                "These commits include a merge, which is kept as it is, so commits can't be moved here. Put them back in order, or pick a commit after the merge."
                    .to_owned(),
            ));
        }
        if let Some(step) = steps.iter().find(|s| s.action.joins()) {
            return Err(Error::Refused(format!(
                "\u{201c}{}\u{201d} can't be folded into another commit while merges are kept. Pick a commit after the merge to squash or fix up.",
                step.summary()
            )));
        }
        let rewrites = |step: &RebaseStep| {
            step.action != RebaseAction::Pick
                || step.new_message.is_some()
                || step.new_author.is_some()
                || step.new_date.is_some()
        };
        let changed: Vec<&str> = steps
            .iter()
            .filter(|step| rewrites(step))
            .map(|step| step.oid.as_str())
            .collect();
        if let Some(merge) = self.merge_made_by_hand(base, &changed)? {
            return Err(Error::Refused(format!(
                "\u{201c}{merge}\u{201d} has conflicts resolved by hand or changes of its own, which making it again after these edits would lose. Edit only commits after it, or keep the ones before it as they are."
            )));
        }
        let mut map = String::new();
        for (index, step) in steps.iter().enumerate() {
            if !rewrites(step) && run.is_none() {
                continue;
            }
            let step_dir = dir.join(format!("step-{index}"));
            std::fs::create_dir_all(&step_dir).map_err(io)?;
            let lines = rebase_todo_full(
                self.git().program(),
                std::slice::from_ref(step),
                &step_dir,
                run,
                &[],
                false,
            )?;
            let file = step_dir.join("todo");
            std::fs::write(&file, lines).map_err(io)?;
            let file = file.to_string_lossy();
            if file.contains(['\t', '\n']) {
                return Err(Error::Refused(
                    "The repository's folder has a tab or line break in its path, which this rebase can't handle.".to_owned(),
                ));
            }
            let _ = writeln!(map, "{}\t{file}", step.oid);
        }
        let map_file = dir.join("steps");
        std::fs::write(&map_file, map).map_err(io)?;
        // The command to run goes after each merge made again too.
        let test_file = dir.join("test");
        let mut test = String::new();
        if let Some(run) = run.map(str::trim).filter(|run| !run.is_empty()) {
            test = test_line(run);
        }
        std::fs::write(&test_file, test).map_err(io)?;
        // Swaps each `pick <commit>` line for that commit's lines, matching
        // Git's short object names, and fails (so Git stops before
        // changing anything) when the list can't be read or a commit to
        // change isn't in Git's plan. Paths come through the environment,
        // as `awk -v` would read backslashes in them as escapes.
        let script = r#"#!/bin/sh
awk '
BEGIN {
    map = ENVIRON["BONSAI_REBASE_STEPS"]; test = ENVIRON["BONSAI_REBASE_TEST"]
    while ((got = (getline line < map)) > 0) { t = index(line, "\t"); file[substr(line, 1, t - 1)] = substr(line, t + 1); want++ }
    if (got < 0) exit 4
    while ((getline line < test) > 0) after = after line "\n"
}
($1 == "pick" || $1 == "p") && length($2) >= 4 {
    for (oid in file) if (index(oid, $2) == 1) {
        n = 0
        while ((r = (getline step < file[oid])) > 0) { print step; n++ }
        if (r < 0 || n == 0) { bad = 1; exit }
        close(file[oid]); used++; delete file[oid]; next
    }
}
{ print }
($1 == "merge" || $1 == "m") && after != "" { printf "%s", after }
END { if (bad) exit 5; if (used != want) exit 3 }
' "$1" > "$1.bonsai" && mv "$1.bonsai" "$1"
"#;
        let script_file = dir.join("edit-todo.sh");
        std::fs::write(&script_file, script).map_err(io)?;
        let mut args: Vec<OsString> = vec![
            "rebase".into(),
            "-i".into(),
            "--autostash".into(),
            // Git would line up fixup! commits before Bonsai sees the plan.
            "--no-autosquash".into(),
            "--rebase-merges=no-rebase-cousins".into(),
        ];
        match base {
            Some(base) => args.push(base.into()),
            None => args.push("--root".into()),
        }
        let editor = format!(
            "BONSAI_REBASE_STEPS={} BONSAI_REBASE_TEST={} sh {}",
            quote(&map_file.to_string_lossy()),
            quote(&test_file.to_string_lossy()),
            quote(&script_file.to_string_lossy())
        );
        let args = with_comment_char(args, self.rebase_comment_char(&[&range_of(base)]));
        match self.integrate_in(args, &editor, reflog_action, true) {
            Err(Error::Failed { record })
                if self.in_progress().is_none()
                    && record.stderr.contains("problem with the editor") =>
            {
                Err(Error::Refused(
                    "Git planned these commits differently than Bonsai expected, so nothing was changed."
                        .to_owned(),
                ))
            }
            other => other,
        }
    }

    /// The summary of a merge after base whose result isn't what Git
    /// would merge by itself (conflicts resolved by hand, or changes of
    /// its own) and that a commit in `changed` comes before, so making it
    /// again would lose that. Needs Git 2.38 for `merge-tree`; older Gits
    /// can't tell, and find none.
    fn merge_made_by_hand(&self, base: Option<&str>, changed: &[&str]) -> Result<Option<String>> {
        if changed.is_empty() || self.git().version() < crate::UPDATE_REFS_SINCE {
            return Ok(None);
        }
        let range = base.map_or_else(|| "HEAD".to_owned(), |base| format!("{base}..HEAD"));
        let merges = self.git().run(
            &self
                .git()
                .command([
                    "log",
                    "--min-parents=2",
                    "--format=%H%x1f%T%x1f%P%x1f%s",
                    range.as_str(),
                ])
                .cwd(self.root()),
        )?;
        for line in merges.stdout_lossy().lines() {
            let mut fields = line.splitn(4, '\u{1f}');
            let (Some(oid), Some(tree), Some(parents), Some(subject)) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            if !changed.iter().any(|step| self.is_ancestor(step, oid)) {
                continue;
            }
            let parents: Vec<&str> = parents.split(' ').collect();
            // An octopus merge can't be checked: it may carry changes of
            // its own that making it again would lose.
            let [first, second] = parents.as_slice() else {
                return Ok(Some(subject.to_owned()));
            };
            let trial = self.git().run_unchecked(
                &self
                    .git()
                    .command(["merge-tree", "--write-tree", "--no-messages", first, second])
                    .cwd(self.root()),
            )?;
            let by_itself =
                trial.status.success() && trial.stdout_lossy().lines().next() == Some(tree);
            if !by_itself {
                return Ok(Some(subject.to_owned()));
            }
        }
        Ok(None)
    }

    /// Other branches on the commits being rewritten, as object name and
    /// full ref name, when `rebase.updateRefs` asks Git to move them along
    /// (Git 2.38 and later). Branches checked out in any worktree stay, as
    /// Git leaves them.
    fn stacked_branches(&self, steps: &[RebaseStep]) -> Result<Vec<(String, String)>> {
        if self.git().version() < crate::UPDATE_REFS_SINCE {
            return Ok(Vec::new());
        }
        let wanted = self
            .git()
            .run_unchecked(
                &self
                    .git()
                    .command(["config", "--type=bool", "rebase.updateRefs"])
                    .cwd(self.root()),
            )
            .is_ok_and(|output| output.status.success() && output.stdout_lossy().trim() == "true");
        if !wanted {
            return Ok(Vec::new());
        }
        let oids: std::collections::HashSet<&str> =
            steps.iter().map(|step| step.oid.as_str()).collect();
        let listed = self
            .git()
            .run(
                &self
                    .git()
                    .command([
                        "for-each-ref",
                        "--format=%(objectname) %(symref)%00%(refname)",
                        "refs/heads/",
                    ])
                    .cwd(self.root()),
            )?
            .stdout_lossy();
        let mut refs = Vec::new();
        for line in listed.lines() {
            let Some((head, name)) = line.split_once('\0') else {
                continue;
            };
            let (oid, symref) = head.split_once(' ').unwrap_or((head, ""));
            // An alias of another branch would move that one twice.
            if !symref.is_empty() || !oids.contains(oid) {
                continue;
            }
            // Checked out, or being rebased or bisected, in any worktree.
            if self.branch_in_use(name)?.is_some() {
                continue;
            }
            refs.push((oid.to_owned(), name.to_owned()));
        }
        Ok(refs)
    }

    /// Splits `target`, a commit on the current branch: an interactive
    /// rebase stops there and undoes the commit, leaving its changes in
    /// the work tree to commit again in parts. Continuing the rebase
    /// replays the commits after it.
    ///
    /// # Errors
    /// When `target` is the first commit, isn't on the current branch, a
    /// merge follows it, or Git fails.
    pub fn split_commit(&self, target: &str) -> Result<Integration> {
        let run = |args: &[&str]| self.git().run(&self.git().command(args).cwd(self.root()));
        let target = Oid::new(
            run(&["rev-parse", "--verify", &format!("{target}^{{commit}}")])?
                .stdout_lossy()
                .trim(),
        );
        if run(&["merge-base", "--is-ancestor", target.as_str(), "HEAD"]).is_err() {
            return Err(Error::Refused(
                "That commit isn't on the current branch.".to_owned(),
            ));
        }
        let Ok(parent) = run(&["rev-parse", "--verify", "-q", &format!("{target}^")]) else {
            return Err(Error::Refused(
                "The first commit can't be split.".to_owned(),
            ));
        };
        let parent = parent.stdout_lossy().trim().to_owned();
        let mut steps = self.rebase_steps(Some(&parent))?;
        if let Some(step) = steps.iter_mut().find(|step| step.oid == target) {
            step.action = RebaseAction::Edit;
        }
        let result = self.rebase_interactive_as(Some(&parent), &steps, None, None)?;
        if result == Integration::Completed && self.in_progress() == Some(crate::InProgress::Rebase)
        {
            run(&["reset", "-q", "HEAD^"])?;
        }
        Ok(result)
    }

    /// Whether a rebase stopped to change a commit by hand, as Split Commit
    /// does, rather than at a conflict.
    #[must_use]
    pub fn rebase_stopped_to_edit(&self) -> bool {
        self.git_dir().join("rebase-merge").join("amend").exists()
    }

    /// Folds the staged changes into `target`, an earlier commit on the
    /// current branch, keeping its message: a fixup commit squashed in by an
    /// interactive rebase. Unstaged changes are stashed and put back. A stop
    /// with conflicts leaves the rebase in progress.
    ///
    /// # Errors
    /// When nothing is staged, `target` isn't on the current branch, a merge
    /// follows it, or Git fails.
    pub fn amend_commit(&self, target: &str) -> Result<Integration> {
        let run = |args: &[&str]| self.git().run(&self.git().command(args).cwd(self.root()));
        let target = Oid::new(
            run(&["rev-parse", "--verify", &format!("{target}^{{commit}}")])?
                .stdout_lossy()
                .trim(),
        );
        if run(&["diff", "--cached", "--quiet"]).is_ok() {
            return Err(Error::Refused(
                "Nothing is staged. Stage the changes to add to the commit first.".to_owned(),
            ));
        }
        if run(&["merge-base", "--is-ancestor", target.as_str(), "HEAD"]).is_err() {
            return Err(Error::Refused(
                "That commit isn't on the current branch.".to_owned(),
            ));
        }
        let parent = run(&["rev-parse", "--verify", "-q", &format!("{target}^")])
            .ok()
            .map(|output| output.stdout_lossy().trim().to_owned());
        if target.as_str() == run(&["rev-parse", "HEAD"])?.stdout_lossy().trim() {
            self.commit_with(&["commit", "--amend", "--no-edit", "-q"])?;
            return Ok(Integration::Completed);
        }
        // Check before committing, so a refusal leaves nothing behind.
        let mut steps = self.rebase_steps(parent.as_deref())?;
        self.commit_with(&["commit", "-q", &format!("--fixup={target}")])?;
        let fixup = run(&["rev-parse", "HEAD"])?
            .stdout_lossy()
            .trim()
            .to_owned();
        let position = steps
            .iter()
            .position(|step| step.oid == target)
            .map_or(1, |index| index + 1);
        steps.insert(
            position,
            RebaseStep {
                action: RebaseAction::Fixup,
                oid: Oid::new(&fixup),
                message: format!("fixup! {target}"),
                new_message: None,
                author: String::new(),
                new_author: None,
                date: String::new(),
                new_date: None,
            },
        );
        // Named so undoing it is a soft reset that leaves the changes staged
        // again, as undoing a commit does.
        self.rebase_interactive_as(
            parent.as_deref(),
            &steps,
            Some(crate::undo::AMEND_ACTION),
            None,
        )
    }

    /// Takes the changes in `patch` (some of `target`'s own diff, as the
    /// diff view selects them) out of `target`, an earlier commit on the
    /// current branch. The commits from `target` on are rewritten in a
    /// scratch worktree, so the files here are never touched: the removed
    /// lines stay in them, as staged changes. Undo puts the branch back.
    /// A commit left with nothing in it is dropped.
    ///
    /// # Errors
    /// When `target` is the first commit or isn't on the current branch, a
    /// merge follows it, the lines aren't part of the commit, later commits
    /// build on the removed lines, or Git fails. Nothing changes then.
    pub fn remove_from_commit(&self, target: &str, patch: &str) -> Result<Integration> {
        let git = self.git();
        let run = |args: &[&str]| git.run(&git.command(args).cwd(self.root()));
        let target = Oid::new(
            run(&["rev-parse", "--verify", &format!("{target}^{{commit}}")])?
                .stdout_lossy()
                .trim(),
        );
        if self.in_progress().is_some() {
            return Err(Error::Refused(
                "Finish or abort the operation in progress first.".to_owned(),
            ));
        }
        let branch = run(&["symbolic-ref", "-q", "HEAD"])
            .map(|o| o.stdout_lossy().trim().to_owned())
            .map_err(|_| Error::Refused("Switch to a branch first.".to_owned()))?;
        if run(&["merge-base", "--is-ancestor", target.as_str(), "HEAD"]).is_err() {
            return Err(Error::Refused(
                "That commit isn't on the current branch.".to_owned(),
            ));
        }
        let Ok(parent) = run(&["rev-parse", "--verify", "-q", &format!("{target}^")]) else {
            return Err(Error::Refused(
                "Changes can't be taken out of the first commit.".to_owned(),
            ));
        };
        let parent = parent.stdout_lossy().trim().to_owned();
        let mut steps = self.rebase_steps(Some(&parent))?;
        let old_head = run(&["rev-parse", "HEAD"])?
            .stdout_lossy()
            .trim()
            .to_owned();
        let tree = self.tree_without(&target, patch)?;
        let parent_tree = run(&["rev-parse", &format!("{parent}^{{tree}}")])?
            .stdout_lossy()
            .trim()
            .to_owned();
        let summary = steps
            .iter()
            .find(|step| step.oid == target)
            .map_or_default(|step| step.summary().to_owned());
        let position = steps.iter().position(|step| step.oid == target);
        if tree == parent_tree {
            // Nothing would be left of the commit: drop it.
            if let Some(index) = position {
                steps[index].action = RebaseAction::Drop;
            }
        } else {
            let fixup = run(&[
                "commit-tree",
                tree.as_str(),
                "-p",
                target.as_str(),
                "-m",
                &format!("fixup! {summary}"),
            ])?
            .stdout_lossy()
            .trim()
            .to_owned();
            steps.insert(
                position.map_or(1, |index| index + 1),
                RebaseStep {
                    action: RebaseAction::Fixup,
                    oid: Oid::new(&fixup),
                    message: format!("fixup! {summary}"),
                    new_message: None,
                    author: String::new(),
                    new_author: None,
                    date: String::new(),
                    new_date: None,
                },
            );
        }
        let new_head = self.rewrite_aside(&old_head, &parent, &steps)?;
        // Logged like amending an earlier commit, so Undo is a soft reset
        // that leaves the index (and the lines) as they are now.
        run(&[
            "update-ref",
            "-m",
            &format!(
                "{}: remove lines from {}",
                crate::undo::AMEND_ACTION,
                target.short()
            ),
            branch.as_str(),
            new_head.as_str(),
            old_head.as_str(),
        ])?;
        Ok(Integration::Completed)
    }

    /// `target`'s tree without the changes in `patch`, built in a scratch
    /// index. Renames and mode changes in the patch's headers stay as the
    /// commit made them; only the selected lines come out.
    fn tree_without(&self, target: &Oid, patch: &str) -> Result<String> {
        if patch_header_lines(patch)
            .any(|line| line.contains(" 120000") || line.contains(" 160000"))
        {
            return Err(Error::Refused(
                "Symbolic links and submodules can't be taken out of a commit line by line."
                    .to_owned(),
            ));
        }
        let git = self.git();
        let index = self
            .git_dir()
            .join(scratch_name("bonsai-remove-from-commit.index"));
        let attempt = |patch: &str| -> Result<String> {
            let scratch = |command: crate::GitCommand| {
                git.run(
                    &command
                        .cwd(self.root())
                        .env("GIT_INDEX_FILE", index.as_os_str()),
                )
            };
            scratch(git.command(["read-tree", target.as_str()]))?;
            scratch(
                git.command([
                    "apply",
                    "--cached",
                    "--reverse",
                    "--whitespace=nowarn",
                    "--recount",
                    "-",
                ])
                .stdin(patch.as_bytes().to_vec()),
            )?;
            Ok(scratch(git.command(["write-tree"]))?
                .stdout_lossy()
                .trim()
                .to_owned())
        };
        let plain = plain_headers(patch);
        // A whole new file comes out as is; anything renamed or re-moded,
        // or some lines of a new file, as plain edits of the file.
        let renamed = patch_header_lines(patch).any(|line| {
            line.starts_with("rename from ")
                || line.starts_with("copy from ")
                || line.starts_with("old mode ")
        });
        let tree = if renamed {
            attempt(&plain)
        } else {
            attempt(patch).or_else(|_| attempt(&plain))
        };
        let _ = std::fs::remove_file(&index);
        tree.map_err(|_| Error::Refused("Those lines aren't part of that commit.".to_owned()))
    }

    /// Runs `steps` on a detached copy of `head` in a scratch worktree and
    /// gives the commit it ends on. Nothing here changes. The scratch tree
    /// checks out no files (only those a conflict needs), runs no hooks and
    /// fetches no LFS content, and is removed however this ends.
    fn rewrite_aside(&self, head: &str, base: &str, steps: &[RebaseStep]) -> Result<String> {
        /// Unregisters and deletes the scratch worktree when dropped.
        struct Aside<'a> {
            repository: &'a Repository,
            place: std::path::PathBuf,
            hooks: std::path::PathBuf,
        }
        impl Drop for Aside<'_> {
            fn drop(&mut self) {
                let git = self.repository.git();
                let _ = git.run(
                    &git.command([
                        "worktree".as_ref(),
                        "remove".as_ref(),
                        "--force".as_ref(),
                        self.place.as_os_str(),
                    ])
                    .cwd(self.repository.root()),
                );
                let _ = std::fs::remove_dir_all(&self.place);
                let _ = std::fs::remove_dir_all(&self.hooks);
            }
        }
        let unique = scratch_name("bonsai-rewrite");
        let aside = Aside {
            repository: self,
            place: std::env::temp_dir().join(&unique),
            hooks: std::env::temp_dir().join(format!("{unique}-hooks")),
        };
        std::fs::create_dir_all(&aside.hooks).map_err(|source| Error::Io {
            path: aside.hooks.clone(),
            source,
        })?;
        let git = self
            .git()
            .clone()
            .with_env("GIT_CONFIG_COUNT", "4")
            .with_env("GIT_CONFIG_KEY_0", "core.hooksPath")
            .with_env("GIT_CONFIG_VALUE_0", aside.hooks.as_os_str())
            .with_env("GIT_CONFIG_KEY_1", "core.sparseCheckout")
            .with_env("GIT_CONFIG_VALUE_1", "true")
            .with_env("GIT_CONFIG_KEY_2", "core.sparseCheckoutCone")
            .with_env("GIT_CONFIG_VALUE_2", "false")
            // The rewrite lands with one update-ref of the branch, so no
            // other branch moves on the way.
            .with_env("GIT_CONFIG_KEY_3", "rebase.updateRefs")
            .with_env("GIT_CONFIG_VALUE_3", "false")
            .with_env("GIT_LFS_SKIP_SMUDGE", "1");
        git.run(
            &git.command([
                "worktree".as_ref(),
                "add".as_ref(),
                "-q".as_ref(),
                "-f".as_ref(),
                "--no-checkout".as_ref(),
                "--detach".as_ref(),
                aside.place.as_os_str(),
                head.as_ref(),
            ])
            .cwd(self.root()),
        )?;
        let admin = git
            .run(
                &git.command(["rev-parse", "--absolute-git-dir"])
                    .cwd(&aside.place),
            )?
            .stdout_lossy()
            .trim()
            .to_owned();
        let info = std::path::Path::new(&admin).join("info");
        let io = |source| Error::Io {
            path: info.clone(),
            source,
        };
        std::fs::create_dir_all(&info).map_err(io)?;
        // A pattern no path matches: files appear only where a step needs
        // them, such as a conflict.
        std::fs::write(info.join("sparse-checkout"), "/.bonsai-no-files\n").map_err(io)?;
        git.run(&git.command(["read-tree", "-mu", "HEAD"]).cwd(&aside.place))?;
        let scratch = Repository::open(&git, &aside.place)?;
        match scratch.rebase_interactive(Some(base), steps) {
            Ok(Integration::Completed) => Ok(git
                .run(&git.command(["rev-parse", "HEAD"]).cwd(&aside.place))?
                .stdout_lossy()
                .trim()
                .to_owned()),
            other => {
                let _ = git.run(&git.command(["rebase", "--abort"]).cwd(&aside.place));
                match other {
                    Err(error) => Err(error),
                    _ => Err(Error::Refused(
                        "Later commits build on those lines, so they can't come out on their own."
                            .to_owned(),
                    )),
                }
            }
        }
    }

    /// Runs a commit that needs no message from an editor.
    /// Commits the staged changes as a `fixup!` of `target`, without
    /// rewriting anything yet: Edit Commits lines it up under `target`
    /// later, so a branch can collect fixes until it is ready to tidy.
    ///
    /// # Errors
    /// When nothing is staged or Git fails.
    pub fn fixup_commit(&self, target: &str) -> Result<Oid> {
        let run = |args: &[&str]| self.git().run(&self.git().command(args).cwd(self.root()));
        if run(&["diff", "--cached", "--quiet"]).is_ok() {
            return Err(Error::Refused(
                "Nothing is staged. Stage the changes for the fixup first.".to_owned(),
            ));
        }
        self.commit_with(&["commit", "-q", &format!("--fixup={target}")])?;
        Ok(Oid::new(run(&["rev-parse", "HEAD"])?.stdout_lossy().trim()))
    }

    /// Commits a new message for `target` as an `amend!` commit, the
    /// way `git commit --fixup=reword:` does: nothing staged goes in, and
    /// Edit Commits gives `target` the message when it folds the commit in.
    ///
    /// # Errors
    /// When the message is empty, `target` isn't a commit, or Git fails.
    pub fn reword_later(&self, target: &str, message: &str) -> Result<Oid> {
        let message = message.trim();
        if message.is_empty() {
            return Err(Error::Refused("The new message is empty.".to_owned()));
        }
        let run = |args: &[&str]| self.git().run(&self.git().command(args).cwd(self.root()));
        // Edit Commits only folds it into a commit the branch has.
        if run(&["merge-base", "--is-ancestor", target, "HEAD"]).is_err() {
            return Err(Error::Refused(
                "That commit isn't on the current branch, so a new message for it would never be used."
                    .to_owned(),
            ));
        }
        let summary = run(&["log", "-1", "--format=%s", "--end-of-options", target])?
            .stdout_lossy()
            .trim()
            .to_owned();
        // `--only` with no paths leaves what is staged out of the commit.
        self.commit_with(&[
            "commit",
            "-q",
            "--allow-empty",
            "--only",
            "--cleanup=verbatim",
            "-m",
            &format!("amend! {summary}"),
            "-m",
            message,
        ])?;
        Ok(Oid::new(run(&["rev-parse", "HEAD"])?.stdout_lossy().trim()))
    }

    fn commit_with(&self, args: &[&str]) -> Result<()> {
        self.git()
            .run(
                &self
                    .git()
                    .command(args)
                    .cwd(self.root())
                    .env("GIT_EDITOR", "true"),
            )
            .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titled(oid: &str, summary: &str) -> RebaseStep {
        RebaseStep {
            action: RebaseAction::Pick,
            oid: Oid::new(oid),
            message: summary.to_owned(),
            new_message: None,
            author: String::new(),
            new_author: None,
            date: String::new(),
            new_date: None,
        }
    }

    #[test]
    fn an_amend_commit_lines_up_and_brings_its_message() {
        let mut steps = vec![
            titled("aaaa1111", "Add login"),
            titled("bbbb2222", "Add logout"),
            titled("cccc3333", "amend! Add login\n\nAdd sign-in\n\nBody"),
            titled("dddd4444", "amend! Add logout"),
        ];
        assert_eq!(autosquash(&mut steps), 2);
        assert_eq!(steps[1].oid.as_str(), "cccc3333");
        assert_eq!(steps[1].action, RebaseAction::Fixup);
        assert_eq!(steps[1].new_message.as_deref(), Some("Add sign-in\n\nBody"));
        // Nothing after its line: a plain fixup.
        assert_eq!(steps[3].action, RebaseAction::Fixup);
        assert_eq!(steps[3].new_message, None);
        assert_eq!(amended_message("fixup! Add login\n\nx"), None);
    }

    #[test]
    fn a_typed_message_wins_over_an_amend_under_it() {
        let dir = std::env::temp_dir().join(format!("bonsai-typed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut steps = vec![
            titled("aaaa1111", "Add login"),
            titled("cccc3333", "amend! Add login\n\nFrom the amend"),
        ];
        autosquash(&mut steps);
        let todo = rebase_todo(Path::new("git"), &steps, &dir).unwrap();
        assert_eq!(todo.matches("commit --amend").count(), 1);
        steps[0].action = RebaseAction::Reword;
        steps[0].new_message = Some("Typed".to_owned());
        let todo = rebase_todo(Path::new("git"), &steps, &dir).unwrap();
        assert_eq!(todo.matches("commit --amend").count(), 1);
        assert_eq!(
            std::fs::read_to_string(dir.join("message-0")).unwrap(),
            "Typed"
        );
    }

    #[test]
    fn autosquash_lines_fixups_up_under_their_targets() {
        let mut steps = vec![
            titled("aaaa1111", "Add login"),
            titled("bbbb2222", "Add logout"),
            titled("cccc3333", "fixup! Add login"),
            titled("dddd4444", "squash! aaaa1111"),
            titled("eeee5555", "fixup! fixup! Add logout"),
            titled("ffff6666", "fixup! Something not here"),
        ];
        assert_eq!(autosquash(&mut steps), 3);
        let order: Vec<(&str, RebaseAction)> =
            steps.iter().map(|s| (s.oid.as_str(), s.action)).collect();
        assert_eq!(
            order,
            [
                ("aaaa1111", RebaseAction::Pick),
                ("cccc3333", RebaseAction::Fixup),
                ("dddd4444", RebaseAction::Squash),
                ("bbbb2222", RebaseAction::Pick),
                ("eeee5555", RebaseAction::Fixup),
                ("ffff6666", RebaseAction::Pick),
            ]
        );
        assert_eq!(autosquash(&mut steps), 0, "already lined up stays put");
    }

    fn step(action: RebaseAction, oid: &str, new_message: Option<&str>) -> RebaseStep {
        RebaseStep {
            action,
            oid: Oid::new(oid),
            message: format!("commit {oid}"),
            new_message: new_message.map(str::to_owned),
            author: String::new(),
            new_author: None,
            date: String::new(),
            new_date: None,
        }
    }

    #[test]
    fn writes_rewords_after_their_squashes() {
        let dir = tempfile::tempdir().unwrap();
        let steps = [
            step(RebaseAction::Reword, "a", Some("New A")),
            step(RebaseAction::Fixup, "b", None),
            step(RebaseAction::Drop, "c", None),
            step(RebaseAction::Pick, "d", None),
            step(RebaseAction::Squash, "e", Some("D and E")),
        ];
        let todo = rebase_todo(Path::new("/usr/bin/git"), &steps, dir.path()).unwrap();
        let lines: Vec<&str> = todo.lines().collect();
        assert!(lines[0].starts_with("exec '/usr/bin/git' rev-parse HEAD > "));
        assert!(lines[0].ends_with("head-0'"));
        assert_eq!(lines[1], "pick a");
        assert_eq!(lines[2], "fixup b");
        // Dropping changes nothing, so the reword can follow it.
        assert_eq!(lines[3], "drop c");
        assert!(lines[4].starts_with("exec test \"$('/usr/bin/git' rev-parse HEAD)\""));
        assert!(lines[4].contains("head-0')\" || '/usr/bin/git' commit --amend"));
        assert!(lines[4].ends_with("message-0'"));
        // The squash's message rewrites the group that starts at d.
        assert!(lines[5].ends_with("head-3'"));
        assert_eq!(lines[6], "pick d");
        assert_eq!(lines[7], "squash e");
        assert!(lines[8].contains("head-3')"));
        assert!(lines[8].ends_with("message-4'"));
        assert_eq!(lines.len(), 9);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("message-0")).unwrap(),
            "New A"
        );
    }

    #[test]
    fn runs_the_command_after_each_finished_commit() {
        let dir = tempfile::tempdir().unwrap();
        let steps = [
            step(RebaseAction::Reword, "a", Some("New A")),
            step(RebaseAction::Fixup, "b", None),
            step(RebaseAction::Drop, "c", None),
            step(RebaseAction::Pick, "d", None),
        ];
        let todo =
            rebase_todo_running(Path::new("git"), &steps, dir.path(), Some(" make test ")).unwrap();
        let lines: Vec<&str> = todo.lines().collect();
        let exec = "exec unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_PREFIX GIT_EDITOR \
                    GIT_SEQUENCE_EDITOR GIT_REFLOG_ACTION GIT_CONFIG_PARAMETERS; make test";
        let test = |n: usize| lines.iter().position(|l| *l == exec) == Some(n);
        // After a's fixup and new message, then after d.
        assert!(lines[4].contains("commit --amend"));
        assert!(test(5), "{todo}");
        assert_eq!(lines[6], "pick d");
        assert_eq!(lines[7], exec);
        assert_eq!(lines.len(), 8);
        assert!(rebase_todo_running(Path::new("git"), &steps, dir.path(), Some("a\nb")).is_err());
        assert!(rebase_todo_running(Path::new("git"), &steps, dir.path(), Some("# x")).is_err());
    }

    #[test]
    fn refuses_an_author_with_a_line_break() {
        let dir = tempfile::tempdir().unwrap();
        let mut changed = step(RebaseAction::Pick, "a", None);
        changed.new_author = Some("A <a@example.com>\nexec rm -rf /".into());
        assert!(rebase_todo(Path::new("git"), &[changed], dir.path()).is_err());
    }

    #[test]
    fn moves_branches_after_their_commits_group() {
        let dir = tempfile::tempdir().unwrap();
        let step = |oid: &str, action| RebaseStep {
            action,
            oid: Oid::new(oid),
            message: format!("{oid}\n"),
            new_message: None,
            author: String::new(),
            new_author: None,
            date: String::new(),
            new_date: None,
        };
        // a dropped first; c fixes up b; e moved before d.
        let steps = [
            step("a", RebaseAction::Drop),
            step("b", RebaseAction::Pick),
            step("c", RebaseAction::Fixup),
            step("e", RebaseAction::Pick),
            step("d", RebaseAction::Pick),
        ];
        let refs: Vec<(String, String)> = [("a", "first"), ("c", "folded"), ("d", "last")]
            .iter()
            .map(|(oid, name)| ((*oid).to_owned(), format!("refs/heads/{name}")))
            .collect();
        let todo =
            rebase_todo_full(Path::new("git"), &steps, dir.path(), None, &refs, true).unwrap();
        assert_eq!(
            todo,
            "update-ref refs/heads/first\ndrop a\npick b\nfixup c\nupdate-ref refs/heads/folded\npick e\npick d\nupdate-ref refs/heads/last\n"
        );
        // From the root, there's no base to move a branch to.
        let todo =
            rebase_todo_full(Path::new("git"), &steps, dir.path(), None, &refs, false).unwrap();
        assert!(!todo.contains("first"));
    }

    #[test]
    fn refuses_to_squash_the_first_commit() {
        let dir = tempfile::tempdir().unwrap();
        let steps = [
            step(RebaseAction::Drop, "a", None),
            step(RebaseAction::Squash, "b", None),
        ];
        assert!(rebase_todo(Path::new("git"), &steps, dir.path()).is_err());
    }

    #[test]
    fn quotes_for_the_shell() {
        assert_eq!(quote("it's"), r"'it'\''s'");
    }
}

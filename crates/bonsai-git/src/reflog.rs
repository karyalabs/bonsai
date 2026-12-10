//! Where HEAD has been, from its reflog, so lost commits can be found and
//! restored.

use std::collections::HashSet;

use crate::{Oid, Repository, Result};

/// What moved HEAD, from the start of a reflog message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReflogAction {
    Commit,
    Amend,
    Checkout,
    Reset,
    Rebase,
    Merge,
    Pull,
    CherryPick,
    Revert,
    Other,
}

/// One move of HEAD, newest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReflogEntry {
    /// Where HEAD pointed after the move.
    pub oid: Oid,
    /// `HEAD@{n}`: how many moves ago.
    pub index: usize,
    /// Seconds since the Unix epoch.
    pub time: i64,
    pub action: ReflogAction,
    /// Git's reflog message, such as `checkout: moving from main to f`.
    pub message: String,
    /// The commit's summary.
    pub summary: String,
    /// Whether no branch, tag, remote branch, stash or HEAD reaches the
    /// commit, so it is gone once the reflog expires.
    pub lost: bool,
}

impl ReflogEntry {
    /// The message in words, such as `Switched from main to f`.
    #[must_use]
    pub fn describe(&self) -> String {
        describe(&self.message)
    }
}

fn action(message: &str) -> ReflogAction {
    let head = message.split(':').next().unwrap_or_default();
    let word = head.split_whitespace().next().unwrap_or_default();
    match word {
        "commit" if head.contains("amend") => ReflogAction::Amend,
        "commit" if head.contains("merge") => ReflogAction::Merge,
        "commit" => ReflogAction::Commit,
        "checkout" | "switch" => ReflogAction::Checkout,
        "reset" => ReflogAction::Reset,
        "rebase" => ReflogAction::Rebase,
        "pull" if head.contains("rebase") => ReflogAction::Rebase,
        "pull" | "fetch" => ReflogAction::Pull,
        "merge" => ReflogAction::Merge,
        "cherry-pick" => ReflogAction::CherryPick,
        "revert" => ReflogAction::Revert,
        _ => ReflogAction::Other,
    }
}

/// The message of the entry for where a ref was before its oldest
/// recorded move, which Git keeps only as that move's old value.
const BEFORE: &str = "(before the recorded moves)";

/// A reflog message in words.
#[must_use]
pub fn describe(message: &str) -> String {
    if message == BEFORE {
        return "Where it was before that".to_owned();
    }
    let (head, rest) = message
        .split_once(": ")
        .map_or((message, ""), |(h, r)| (h, r.trim()));
    // A branch's own reflog: what moved it, rather than HEAD. A fetch
    // that `pull` ran says `pull` too, with words in lower case.
    let fetched = (head.starts_with("fetch") || (head.starts_with("pull") && !head.contains('(')))
        && matches!(rest, "fast-forward" | "forced-update" | "storing head");
    if fetched {
        return match rest {
            "forced-update" => "Fetched after a force push",
            "storing head" => "Fetched the first time",
            _ => "Fetched",
        }
        .to_owned();
    }
    if head.starts_with("fetch") {
        return "Fetched".to_owned();
    }
    if head == "branch" {
        if let Some(from) = rest.strip_prefix("Created from ") {
            return format!("Created from {from}");
        }
        if let Some(to) = rest.strip_prefix("Reset to ") {
            return format!("Moved to {to}");
        }
    }
    if message.starts_with("update by push") {
        return "Pushed".to_owned();
    }
    if let Some(moves) = rest.strip_prefix("moving from ")
        && let Some((from, to)) = moves.split_once(" to ")
        && head.starts_with("checkout")
    {
        return format!("Switched from {from} to {to}");
    }
    let said = match action(message) {
        ReflogAction::Commit if head.contains("initial") => "Committed the first commit",
        ReflogAction::Commit => "Committed",
        ReflogAction::Amend => "Amended",
        ReflogAction::Reset => {
            return match rest.strip_prefix("moving to ") {
                Some(target) => format!("Reset to {target}"),
                None => "Reset".to_owned(),
            };
        }
        ReflogAction::Rebase => {
            if head.contains("finish") {
                "Finished a rebase"
            } else if head.contains("start") {
                "Started a rebase"
            } else if head.contains("abort") {
                "Aborted a rebase"
            } else {
                "Rebased"
            }
        }
        ReflogAction::Merge if head.starts_with("merge ") => {
            return format!("Merged {}", head.trim_start_matches("merge ").trim());
        }
        ReflogAction::Merge => "Merged",
        ReflogAction::Pull => "Pulled",
        ReflogAction::CherryPick => "Cherry-picked",
        ReflogAction::Revert => "Reverted",
        ReflogAction::Checkout => "Switched",
        ReflogAction::Other => {
            let mut chars = message.chars();
            return chars
                .next()
                .map_or_default(|c| c.to_uppercase().chain(chars).collect());
        }
    };
    said.to_owned()
}

const FIELD: char = '\u{1f}';

impl Repository {
    /// HEAD's latest `limit` moves, newest first. A repository whose HEAD
    /// has no reflog, such as a new one, has none.
    ///
    /// # Errors
    /// When Git can't tell which commits are still reachable.
    pub fn reflog(&self, limit: usize) -> Result<Vec<ReflogEntry>> {
        self.reflog_of("HEAD", limit)
    }

    /// The latest `limit` moves of `refname` (`HEAD` or a full ref name,
    /// such as `refs/remotes/origin/main`), newest first: for a branch,
    /// each commit, reset, fetch and push that moved it, so commits a
    /// force push or a reset left behind can be found. A ref with no
    /// reflog has none.
    ///
    /// # Errors
    /// When `refname` isn't HEAD or a full ref name, or Git can't tell
    /// which commits are still reachable.
    pub fn reflog_of(&self, refname: &str, limit: usize) -> Result<Vec<ReflogEntry>> {
        if refname != "HEAD" && !refname.starts_with("refs/") {
            return Err(crate::Error::Refused(format!(
                "{refname} isn't a full ref name."
            )));
        }
        let limit_count = limit;
        let limit = format!("-n{limit}");
        let output = self.git().run_unchecked(
            &self
                .git()
                .command([
                    "log",
                    "-g",
                    "-z",
                    "--date=unix",
                    "--format=%H%x1f%gd%x1f%gs%x1f%s",
                    &limit,
                    refname,
                    "--",
                ])
                .cwd(self.root()),
        )?;
        if !output.status.success() {
            return Ok(Vec::new());
        }
        let text = output.stdout_lossy();
        let mut entries: Vec<ReflogEntry> = text
            .split('\0')
            .filter(|r| !r.trim().is_empty())
            .enumerate()
            .filter_map(|(index, record)| {
                let mut fields = record.trim_start_matches('\n').splitn(4, FIELD);
                let oid = Oid::new(fields.next()?);
                let selector = fields.next()?;
                let time = selector
                    .rsplit_once("@{")
                    .and_then(|(_, t)| t.trim_end_matches('}').parse().ok())
                    .unwrap_or(0);
                let message = fields.next()?.to_owned();
                let summary = fields.next().unwrap_or_default().to_owned();
                Some(ReflogEntry {
                    oid,
                    index,
                    time,
                    action: action(&message),
                    message,
                    summary,
                    lost: false,
                })
            })
            .collect();
        // Where the ref was before its oldest recorded move, such as the
        // commit a clone's remote branch had before a forced fetch: Git
        // reads `ref@{n}` one past the oldest move as that move's old value.
        if let Some(oldest) = entries.last()
            && entries.len() < limit_count
        {
            let before = self.git().run_unchecked(
                &self
                    .git()
                    .command([
                        "rev-parse",
                        "--verify",
                        "-q",
                        &format!("{refname}@{{{}}}^{{commit}}", entries.len()),
                    ])
                    .cwd(self.root()),
            )?;
            // Only past the true oldest move: `log -g` skips moves to
            // commits that are gone, so the count can fall short.
            let past = self.git().run_unchecked(
                &self
                    .git()
                    .command([
                        "rev-parse",
                        "--verify",
                        "-q",
                        &format!("{refname}@{{{}}}", entries.len() + 1),
                    ])
                    .cwd(self.root()),
            )?;
            let oid = before.stdout_lossy().trim().to_owned();
            if before.status.success()
                && !past.status.success()
                && !oid.is_empty()
                && oid != oldest.oid.as_str()
            {
                let summary = self
                    .git()
                    .run(
                        &self
                            .git()
                            .command(["log", "-1", "--format=%s", &oid, "--"])
                            .cwd(self.root()),
                    )
                    .map_or_default(|o| o.stdout_lossy().trim().to_owned());
                entries.push(ReflogEntry {
                    oid: Oid::new(oid),
                    index: entries.len(),
                    // Unknown: Git didn't record when it got there.
                    time: 0,
                    action: ReflogAction::Other,
                    message: BEFORE.to_owned(),
                    summary,
                    lost: false,
                });
            }
        }
        let lost = self.unreachable(entries.iter().map(|e| &e.oid))?;
        for entry in &mut entries {
            entry.lost = lost.contains(&entry.oid);
        }
        Ok(entries)
    }

    /// Which of `oids` no ref or HEAD reaches.
    fn unreachable<'a>(&self, oids: impl Iterator<Item = &'a Oid>) -> Result<HashSet<Oid>> {
        let wanted: HashSet<&Oid> = oids.collect();
        if wanted.is_empty() {
            return Ok(HashSet::new());
        }
        let mut args: Vec<&str> = vec!["rev-list"];
        args.extend(wanted.iter().map(|oid| oid.as_str()));
        args.extend(["--not", "--exclude=refs/bonsai/*", "--all"]);
        let output = self.git().run(&self.git().command(args).cwd(self.root()))?;
        Ok(output
            .stdout_lossy()
            .lines()
            .map(Oid::new)
            .filter(|oid| wanted.contains(oid))
            .collect())
    }
}

/// What the current branch's last pull brought in: the commits in
/// `before..after`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastPull {
    pub branch: String,
    /// The branch before the pull.
    pub before: Oid,
    /// Where what came in starts: `before`, or for a rebasing pull the
    /// commit it and the upstream last shared, so the branch's own commits
    /// don't show as left behind.
    pub since: Oid,
    /// What came in: the branch after a fast-forward or merge, or the
    /// upstream it was rebased onto, so the branch's own rebased commits
    /// don't count as new.
    pub after: Oid,
    /// Seconds since the Unix epoch.
    pub time: i64,
}

impl Repository {
    /// The current branch's last pull, from its reflog; `None` when it has
    /// none there. A pull that stopped on a conflict counts once it was
    /// finished: the merge committed, or the rebase continued.
    ///
    /// # Errors
    /// When HEAD isn't on a branch, or Git fails.
    pub fn last_pull(&self) -> Result<Option<LastPull>> {
        let git = self.git();
        let run = |args: &[&str]| git.run(&git.command(args).cwd(self.root()));
        let branch = git.run_unchecked(
            &git.command(["symbolic-ref", "-q", "--short", "HEAD"])
                .cwd(self.root()),
        )?;
        if !branch.status.success() {
            return Err(crate::Error::Refused(
                "You're not on a branch, so there's no pull to show.".to_owned(),
            ));
        }
        let branch = branch.stdout_lossy().trim().to_owned();
        let read_log = |name: &str| -> Result<Vec<RawEntry>> {
            let path = run(&["rev-parse", "--git-path", name])?;
            let path = self.root().join(path.stdout_lossy().trim());
            Ok(std::fs::read_to_string(path)
                .map_or_default(|text| text.lines().filter_map(RawEntry::parse).collect()))
        };
        let entries = read_log(&format!("logs/refs/heads/{branch}"))?;
        let mut head_log: Option<Vec<RawEntry>> = None;
        for entry in entries.iter().rev() {
            if entry.old.bytes().all(|b| b == b'0') {
                continue;
            }
            let message = entry.message.as_str();
            let pulled = if message.starts_with("pull") {
                true
            } else if let Some(rest) = message.strip_prefix("commit (merge): ") {
                // A pull's merge, committed after resolving conflicts.
                rest.starts_with("Merge branch '") && rest.contains("' of ")
                    || rest.starts_with("Merge remote-tracking branch '")
            } else if message.starts_with("rebase (finish): ") {
                // A pull's rebase, continued after resolving conflicts: the
                // rebase that HEAD's reflog last started.
                let head =
                    head_log.get_or_insert_with(|| read_log("logs/HEAD").unwrap_or_default());
                head.iter()
                    .rev()
                    .filter(|e| e.time <= entry.time)
                    .find(|e| e.message.contains("(start)"))
                    .is_some_and(|e| e.message.starts_with("pull"))
            } else {
                false
            };
            if !pulled {
                continue;
            }
            // A rebase names what it went onto; a merge brought in its
            // second parent; a fast-forward is where the branch went.
            let onto = message
                .contains("(finish): ")
                .then(|| message.rsplit_once(" onto ").map(|(_, oid)| oid.trim()))
                .flatten()
                .filter(|oid| {
                    matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
                });
            let after = match onto {
                Some(onto) => onto.to_owned(),
                None => run(&["rev-parse", "-q", "--verify", &format!("{}^2", entry.new)])
                    .map(|output| output.stdout_lossy().trim().to_owned())
                    .ok()
                    .filter(|_| message.contains("Merge"))
                    .unwrap_or_else(|| entry.new.clone()),
            };
            let since = run(&["merge-base", &entry.old, &after])
                .map(|output| output.stdout_lossy().trim().to_owned())
                .ok()
                .filter(|since| !since.is_empty())
                .unwrap_or_else(|| entry.old.clone());
            return Ok(Some(LastPull {
                branch,
                before: Oid::new(&entry.old),
                since: Oid::new(since),
                after: Oid::new(after),
                time: entry.time,
            }));
        }
        Ok(None)
    }
}

/// One line of a reflog file: `<old> <new> <who> <time> <zone>\t<message>`.
struct RawEntry {
    old: String,
    new: String,
    time: i64,
    message: String,
}

impl RawEntry {
    fn parse(line: &str) -> Option<Self> {
        let (head, message) = line.split_once('\t')?;
        let mut fields = head.split(' ');
        let old = fields.next()?.to_owned();
        let new = fields.next()?.to_owned();
        let mut tail = head.rsplitn(3, ' ');
        let _zone = tail.next()?;
        let time = tail.next()?.parse().ok()?;
        Some(Self {
            old,
            new,
            time,
            message: message.to_owned(),
        })
    }
}

/// How many of HEAD's latest moves are read for recent branches.
const RECENT_MOVES: usize = 2_000;

/// The branch names in HEAD's switches, newest first and each once, from
/// reflog subjects such as `checkout: moving from main to feature`.
fn recent_from_subjects<'a>(subjects: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for subject in subjects {
        let Some(moves) = subject.strip_prefix("checkout: moving from ") else {
            continue;
        };
        // The "from" side is a branch name or a commit, never with a
        // space, so the first " to " ends it.
        let Some((from, to)) = moves.split_once(" to ") else {
            continue;
        };
        for name in [to, from] {
            if !name.is_empty() && seen.insert(name.to_owned()) {
                names.push(name.to_owned());
            }
        }
    }
    names
}

impl Repository {
    /// Names HEAD was on lately, newest first, from the reflog's branch
    /// switches. Includes the current branch, detached commits and names
    /// since deleted; callers keep those they want.
    ///
    /// # Errors
    /// Never for a missing reflog, which gives an empty list.
    pub fn recent_branches(&self) -> Result<Vec<String>> {
        let git = self.git();
        let count = format!("-n{RECENT_MOVES}");
        let output = git.run_unchecked(
            &git.command([
                "reflog",
                "show",
                "--format=%gs",
                count.as_str(),
                "HEAD",
                "--",
            ])
            .cwd(self.root()),
        )?;
        if !output.status.success() {
            return Ok(Vec::new());
        }
        Ok(recent_from_subjects(output.stdout_lossy().lines()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_recent_branches_newest_first() {
        let subjects = [
            "checkout: moving from feature to main",
            "commit: Work",
            "checkout: moving from main to feature",
            "checkout: moving from 1a2b3c4 to main",
            "checkout: moving from fix to 1a2b3c4",
        ];
        assert_eq!(
            recent_from_subjects(subjects.into_iter()),
            ["main", "feature", "1a2b3c4", "fix"]
        );
    }

    #[test]
    fn describes_reflog_messages_in_words() {
        for (message, said) in [
            (
                "checkout: moving from main to feature",
                "Switched from main to feature",
            ),
            ("reset: moving to HEAD~1", "Reset to HEAD~1"),
            ("commit (amend): Fix typo", "Amended"),
            ("commit (initial): First", "Committed the first commit"),
            ("commit: Add a thing", "Committed"),
            (
                "rebase (finish): returning to refs/heads/main",
                "Finished a rebase",
            ),
            ("rebase -i (start): checkout main", "Started a rebase"),
            ("pull --rebase (finish): returning", "Finished a rebase"),
            ("merge feature: Fast-forward", "Merged feature"),
            ("cherry-pick: Add a thing", "Cherry-picked"),
            ("branch: Created from HEAD", "Created from HEAD"),
            ("branch: Reset to v1", "Moved to v1"),
            ("fetch origin: fast-forward", "Fetched"),
            ("fetch: forced-update", "Fetched after a force push"),
            ("pull: forced-update", "Fetched after a force push"),
            ("pull --rebase origin main: fast-forward", "Fetched"),
            ("fetch -q origin: fast-forward", "Fetched"),
            ("pull --rebase (pick): fix forced-update", "Rebased"),
            ("pull: Fast-forward", "Pulled"),
            ("update by push", "Pushed"),
        ] {
            assert_eq!(describe(message), said, "{message}");
        }
        assert_eq!(action("pull: Fast-forward"), ReflogAction::Pull);
        assert_eq!(action("commit (merge): Merge x"), ReflogAction::Merge);
    }
}

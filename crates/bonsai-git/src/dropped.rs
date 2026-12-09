//! Finding stashes that were dropped or cleared, whose commits Git keeps
//! until garbage collection, and putting them back on the stash list.

use std::collections::HashSet;

use crate::{Error, Oid, Repository, Result};

/// A stash no longer on the stash list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedStash {
    pub oid: Oid,
    /// Seconds since the Unix epoch, when it was saved.
    pub time: i64,
    /// Its message, such as `On main: half-done notes`.
    pub message: String,
}

const FIELD: char = '\u{1f}';

/// Whether a commit reads as one `git stash` made: two or three parents
/// (HEAD, the index, and untracked files), a message Git starts with
/// `WIP on ` or `On `, and an index commit whose message starts with
/// `index on `.
fn stash_message(message: &str) -> bool {
    (message.starts_with("WIP on ") || message.starts_with("On ")) && message.contains(": ")
}

/// A stash `rebase --autostash` or `merge --autostash` made and applied
/// again on its own, which nobody dropped.
fn autostash(message: &str) -> bool {
    message.ends_with(": autostash")
}

impl Repository {
    /// Stashes that were dropped or cleared but whose commits are still in
    /// the object store, newest first. Git's `fsck` reads every object, so
    /// this can take a while in a large repository.
    ///
    /// # Errors
    /// When Git can't check the object store.
    pub fn dropped_stashes(&self) -> Result<Vec<DroppedStash>> {
        // Dangling commits are the tips nothing points to, which is what a
        // dropped stash is. A damaged repository makes fsck fail, but it
        // still lists what it found, and that is when recovery matters.
        let fsck = self.git().run_unchecked(
            &self
                .git()
                .command([
                    "fsck",
                    "--no-reflogs",
                    "--no-progress",
                    "--connectivity-only",
                ])
                .cwd(self.root()),
        )?;
        if !fsck.status.success() && fsck.stdout.is_empty() {
            return Err(Error::Refused(format!(
                "Git couldn't check the repository: {}",
                String::from_utf8_lossy(&fsck.stderr).trim()
            )));
        }
        // Stashes still listed live only in refs/stash's reflog, which
        // `--no-reflogs` ignores, so they show up here too.
        let listed: HashSet<String> = self
            .git()
            .run_unchecked(
                &self
                    .git()
                    .command(["log", "-g", "--format=%H", "refs/stash", "--"])
                    .cwd(self.root()),
            )?
            .stdout_lossy()
            .lines()
            .map(str::to_owned)
            .collect();
        let candidates: Vec<String> = fsck
            .stdout_lossy()
            .lines()
            .filter_map(|line| line.strip_prefix("dangling commit "))
            .map(|oid| oid.trim().to_owned())
            .filter(|oid| !listed.contains(oid))
            .collect();
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let stdin = candidates.join("\n") + "\n";
        let output = self.git().run(
            &self
                .git()
                .command([
                    "log",
                    "--no-walk=unsorted",
                    "--stdin",
                    "-z",
                    "--format=%H%x1f%P%x1f%ct%x1f%s",
                ])
                .cwd(self.root())
                .stdin(stdin),
        )?;
        let text = output.stdout_lossy();
        let records: Vec<(String, Vec<String>, i64, String)> = text
            .split('\0')
            .filter(|r| !r.trim().is_empty())
            .filter_map(|record| {
                let mut fields = record.trim_start_matches('\n').splitn(4, FIELD);
                let oid = fields.next()?.to_owned();
                let parents = fields
                    .next()?
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect();
                let time = fields.next()?.parse().ok()?;
                let message = fields.next()?.to_owned();
                Some((oid, parents, time, message))
            })
            .collect();
        let maybe: Vec<&(String, Vec<String>, i64, String)> = records
            .iter()
            .filter(|(_, parents, _, message)| {
                (2..=3).contains(&parents.len()) && stash_message(message) && !autostash(message)
            })
            .collect();
        if maybe.is_empty() {
            return Ok(Vec::new());
        }
        // The index commit is each stash's second parent.
        let stdin = maybe
            .iter()
            .map(|(_, parents, _, _)| parents[1].as_str())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let index = self.git().run(
            &self
                .git()
                .command([
                    "log",
                    "--no-walk=unsorted",
                    "--stdin",
                    "-z",
                    "--format=%H%x1f%P%x1f%s",
                ])
                .cwd(self.root())
                .stdin(stdin),
        )?;
        // Each index commit, by its hash: its parent and message.
        let index_commits: std::collections::HashMap<String, (String, String)> = index
            .stdout_lossy()
            .split('\0')
            .filter_map(|record| {
                let mut fields = record.trim_start_matches('\n').splitn(3, FIELD);
                let oid = fields.next()?.to_owned();
                let parent = fields.next()?.to_owned();
                let message = fields.next()?.to_owned();
                Some((oid, (parent, message)))
            })
            .collect();
        let mut stashes: Vec<DroppedStash> = maybe
            .into_iter()
            .filter(|(_, parents, _, _)| {
                // Git makes the index commit on top of the stash's HEAD.
                index_commits
                    .get(&parents[1])
                    .is_some_and(|(parent, message)| {
                        *parent == parents[0] && message.starts_with("index on ")
                    })
            })
            .map(|(oid, _, time, message)| DroppedStash {
                oid: Oid::new(oid),
                time: *time,
                message: message.clone(),
            })
            .collect();
        stashes.sort_by_key(|stash| std::cmp::Reverse(stash.time));
        Ok(stashes)
    }

    /// Puts a dropped stash back at the top of the stash list.
    ///
    /// # Errors
    /// When `stash` isn't a commit Git can store as a stash.
    pub fn restore_dropped_stash(&self, stash: &DroppedStash) -> Result<()> {
        let listed = self.git().run_unchecked(
            &self
                .git()
                .command(["log", "-g", "--format=%H", "refs/stash", "--"])
                .cwd(self.root()),
        )?;
        if listed
            .stdout_lossy()
            .lines()
            .any(|oid| oid == stash.oid.as_str())
        {
            return Err(Error::Refused(
                "That stash is already on the stash list.".to_owned(),
            ));
        }
        self.git().run(
            &self
                .git()
                .command(["stash", "store", "-m", &stash.message, stash.oid.as_str()])
                .cwd(self.root()),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_stash_messages() {
        assert!(stash_message("WIP on main: abc Fix"));
        assert!(stash_message("On main: notes"));
        assert!(!stash_message("On second thought"));
        assert!(!stash_message("Merge branch 'x'"));
        assert!(autostash("On main: autostash"));
        assert!(!autostash("On main: notes"));
    }
}

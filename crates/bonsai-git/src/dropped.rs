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
fn stash_shaped(parents: usize, message: &str, index_message: &str) -> bool {
    (2..=3).contains(&parents)
        && (message.starts_with("WIP on ") || message.starts_with("On "))
        && index_message.starts_with("index on ")
}

impl Repository {
    /// Stashes that were dropped or cleared but whose commits are still in
    /// the object store, newest first. Git's `fsck` reads every object, so
    /// this can take a while in a large repository.
    ///
    /// # Errors
    /// When Git can't check the object store.
    pub fn dropped_stashes(&self) -> Result<Vec<DroppedStash>> {
        let fsck = self.git().run(
            &self
                .git()
                .command([
                    "fsck",
                    "--unreachable",
                    "--no-reflogs",
                    "--no-progress",
                    "--connectivity-only",
                ])
                .cwd(self.root()),
        )?;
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
            .filter_map(|line| line.strip_prefix("unreachable commit "))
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
            .filter(|(_, parents, _, message)| stash_shaped(parents.len(), message, "index on "))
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
                    "--format=%H%x1f%s",
                ])
                .cwd(self.root())
                .stdin(stdin),
        )?;
        let index_messages: std::collections::HashMap<String, String> = index
            .stdout_lossy()
            .split('\0')
            .filter_map(|record| {
                let (oid, message) = record.trim_start_matches('\n').split_once(FIELD)?;
                Some((oid.to_owned(), message.to_owned()))
            })
            .collect();
        let mut stashes: Vec<DroppedStash> = maybe
            .into_iter()
            .filter(|(_, parents, _, message)| {
                index_messages
                    .get(&parents[1])
                    .is_some_and(|index| stash_shaped(parents.len(), message, index))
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
        if stash.message.contains('\n') {
            return Err(Error::Refused(
                "That stash's message can't be stored.".to_owned(),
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
    fn recognises_stash_commits() {
        assert!(stash_shaped(
            2,
            "WIP on main: abc Fix",
            "index on main: abc Fix"
        ));
        assert!(stash_shaped(3, "On main: notes", "index on main: abc Fix"));
        assert!(!stash_shaped(1, "On main: notes", "index on main: abc Fix"));
        assert!(!stash_shaped(
            2,
            "Merge branch 'x'",
            "index on main: abc Fix"
        ));
        assert!(!stash_shaped(2, "On main: notes", "Add a thing"));
    }
}

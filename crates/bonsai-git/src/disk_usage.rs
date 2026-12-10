//! Where a repository's room goes: what each branch alone holds, what
//! stashes hold, and what only reflogs still reach.
//!
//! `rev-list --disk-usage` with negative refs over-counts a lot: without
//! bitmaps, negatives only mark the trees at the boundary, so content a
//! branch shares with others by cherry-pick, rebase or squash merge counts
//! as its own. So each group's walk only gives candidates; one walk over
//! every other ref then drops what those reach, objects two groups share
//! are dropped too, and `cat-file` sizes the rest.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
};

use crate::{CancelToken, Repository, Result};

/// At most this many branches are measured, in name order.
const MAX_BRANCHES: usize = 200;

/// Room, in bytes on disk, that only some refs reach.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiskUsage {
    /// Measured local branches (never the current one) with room no other
    /// ref reaches, biggest first.
    pub branches: Vec<BranchUsage>,
    /// Branches left unmeasured, past the cap.
    pub unmeasured: usize,
    /// What only stashes hold.
    pub stashes: u64,
    /// What only reflogs still reach: Recover Lost Commits can bring it
    /// back, and Git lets it go after `gc.reflogExpireUnreachable`.
    pub reflog_only: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchUsage {
    pub name: String,
    pub bytes: u64,
}

/// A set of refs measured together.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Group {
    Branch(usize),
    Stashes,
    Reflog,
}

impl Repository {
    /// Object ids `args` lists, one per line.
    fn object_list(&self, args: Vec<OsString>, cancel: Option<&CancelToken>) -> Result<String> {
        let mut command = self
            .git()
            .command(args)
            // Keeps Git 2.44 and later from downloading what a partial clone
            // left on the server; `--missing=allow-any` covers older ones.
            .env("GIT_NO_LAZY_FETCH", "1")
            .cwd(self.root());
        if let Some(cancel) = cancel {
            command = command.cancel(cancel.clone());
        }
        Ok(self.git().run(&command)?.stdout_lossy())
    }

    /// Where the room goes: see [`DiskUsage`]. With `only`, measures just
    /// those branches, and not stashes or reflogs.
    ///
    /// # Errors
    /// When Git can't list the refs or walk the rest of the history, or
    /// `cancel` stops it. A branch whose walk fails is left out.
    pub fn disk_usage(
        &self,
        only: Option<&[String]>,
        cancel: Option<&CancelToken>,
    ) -> Result<DiskUsage> {
        let git = self.git();
        let heads = git.run(
            &git.command(["for-each-ref", "--format=%(HEAD)%(refname)", "refs/heads"])
                .cwd(self.root()),
        )?;
        let heads = heads.stdout_lossy();
        let mut branches: Vec<&str> = heads
            .lines()
            .filter(|line| !line.starts_with('*'))
            .map(|line| line.trim_start_matches(' '))
            .filter(|name| {
                only.is_none_or(|only| {
                    only.iter()
                        .any(|wanted| name.strip_prefix("refs/heads/") == Some(wanted))
                })
            })
            .collect();
        let unmeasured = branches.len().saturating_sub(MAX_BRANCHES);
        branches.truncate(MAX_BRANCHES);
        let stashes: Vec<OsString> = if only.is_some() {
            Vec::new()
        } else {
            let output = git.run_unchecked(
                &git.command(["log", "-g", "--format=%H", "refs/stash"])
                    .cwd(self.root()),
            )?;
            if output.status.success() {
                output.stdout_lossy().lines().map(OsString::from).collect()
            } else {
                Vec::new()
            }
        };
        let walk = |positive: Vec<OsString>, negative: Vec<OsString>| -> Vec<OsString> {
            let mut args: Vec<OsString> = [
                "rev-list",
                "--objects",
                "--no-object-names",
                "--missing=allow-any",
            ]
            .map(OsString::from)
            .to_vec();
            args.extend(positive);
            args.push("--not".into());
            args.extend(negative);
            args
        };

        // Every walk leaves out what refs outside the groups reach, so
        // content two measured branches share shows up in both lists.
        let mut outside: Vec<OsString> = branches
            .iter()
            .map(|name| OsString::from(format!("--exclude={name}")))
            .collect();
        if !stashes.is_empty() {
            outside.push("--exclude=refs/stash".into());
        }
        outside.push("--all".into());

        // Candidates: what each group reaches that the others' boundaries
        // don't. Over-lists, never under-lists. Content in two groups is
        // neither's alone, except that what the reflog shares with a branch
        // or stash stays theirs: amend and rebase leftovers share files
        // with the tip.
        let mut found: HashMap<String, Option<Group>> = HashMap::new();
        let mut add = |group: Group, list: &str| {
            for oid in list.lines() {
                found
                    .entry(oid.to_owned())
                    .and_modify(|seen| {
                        *seen = match (*seen, group) {
                            (Some(Group::Reflog), group) => Some(group),
                            (seen, Group::Reflog) => seen,
                            (Some(seen), group) if seen == group => Some(seen),
                            _ => None,
                        };
                    })
                    .or_insert(Some(group));
            }
        };
        let mut measured = vec![true; branches.len()];
        for (i, name) in branches.iter().enumerate() {
            match self.object_list(walk(vec![(*name).into()], outside.clone()), cancel) {
                Ok(list) => add(Group::Branch(i), &list),
                Err(crate::Error::Cancelled) => return Err(crate::Error::Cancelled),
                // Left out, and so counted as any other ref below.
                Err(_) => measured[i] = false,
            }
        }
        if !stashes.is_empty() {
            let list = self.object_list(walk(stashes.clone(), outside.clone()), cancel)?;
            add(Group::Stashes, &list);
        }
        if only.is_none() {
            let mut negative: Vec<OsString> = vec!["--all".into()];
            negative.extend(stashes.iter().cloned());
            let list = self.object_list(walk(vec!["--reflog".into()], negative), cancel)?;
            add(Group::Reflog, &list);
        }
        found.retain(|_, group| group.is_some());
        if found.is_empty() {
            return Ok(DiskUsage {
                unmeasured,
                ..DiskUsage::default()
            });
        }

        // Every other ref: what it reaches isn't any group's alone.
        // Streamed: a whole history's object list can be very long.
        let mut args: Vec<OsString> = [
            "rev-list",
            "--objects",
            "--no-object-names",
            "--missing=allow-any",
        ]
        .map(OsString::from)
        .to_vec();
        args.extend(
            branches
                .iter()
                .zip(&measured)
                .filter(|(_, measured)| **measured)
                .map(|(name, _)| OsString::from(format!("--exclude={name}"))),
        );
        if !stashes.is_empty() {
            args.push("--exclude=refs/stash".into());
        }
        args.push("--all".into());
        {
            let mut stream = git.stream(
                &git.command(args)
                    .env("GIT_NO_LAZY_FETCH", "1")
                    .cwd(self.root()),
            )?;
            while let Some(record) = stream.next_record(b'\n')? {
                if cancel.is_some_and(CancelToken::is_cancelled) {
                    return Err(crate::Error::Cancelled);
                }
                found.remove(String::from_utf8_lossy(&record).trim());
                if found.is_empty() {
                    break;
                }
            }
        }
        if found.is_empty() {
            return Ok(DiskUsage {
                unmeasured,
                ..DiskUsage::default()
            });
        }

        // What's left, sized as stored.
        let mut input = String::new();
        for oid in found.keys() {
            input.push_str(oid);
            input.push('\n');
        }
        let mut command = git
            .command(["cat-file", "--batch-check=%(objectname) %(objectsize:disk)"])
            .env("GIT_NO_LAZY_FETCH", "1")
            .cwd(self.root())
            .stdin(input.into_bytes());
        if let Some(cancel) = cancel {
            command = command.cancel(cancel.clone());
        }
        let sizes = git.run(&command)?;
        let mut per_group: HashMap<Group, u64> = HashMap::new();
        let mut seen: HashSet<&str> = HashSet::new();
        let sizes = sizes.stdout_lossy();
        for line in sizes.lines() {
            let mut parts = line.split(' ');
            let (Some(oid), Some(size)) = (parts.next(), parts.next()) else {
                continue;
            };
            let (Ok(size), Some(Some(group))) = (size.parse::<u64>(), found.get(oid)) else {
                continue;
            };
            if seen.insert(oid) {
                *per_group.entry(*group).or_default() += size;
            }
        }
        let mut usage = DiskUsage {
            unmeasured,
            stashes: per_group.get(&Group::Stashes).copied().unwrap_or(0),
            reflog_only: per_group.get(&Group::Reflog).copied().unwrap_or(0),
            branches: branches
                .iter()
                .enumerate()
                .filter_map(|(i, name)| {
                    let bytes = per_group.get(&Group::Branch(i)).copied()?;
                    Some(BranchUsage {
                        name: name.trim_start_matches("refs/heads/").to_owned(),
                        bytes,
                    })
                })
                .collect(),
        };
        usage
            .branches
            .sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
        Ok(usage)
    }
}

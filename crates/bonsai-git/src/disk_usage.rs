//! Where a repository's room goes: what each branch alone holds, what
//! stashes hold, and what only reflogs still reach.
//!
//! `rev-list --disk-usage` with negative refs over-counts a lot: without
//! bitmaps, negatives only mark the trees at the boundary, so content a
//! branch shares with others by cherry-pick, rebase or squash merge counts
//! as its own. So each group's walk only gives candidates; one walk over
//! every other ref then drops what those reach, objects two groups share
//! are dropped too, and `cat-file` sizes the rest.
//!
//! With a reachability bitmap (Optimize writes one), negatives are exact
//! and cheap, so each group is one `rev-list --disk-usage` instead.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    path::PathBuf,
    time::{Duration, Instant},
};

use crate::{CancelToken, Repository, Result};

/// A bitmap that takes longer than this to size everything is too stale
/// to beat the long way.
const STALE_BITMAP: Duration = Duration::from_secs(1);
/// And each further size may take this long on average.
const STALE_BITMAP_EACH: Duration = Duration::from_millis(100);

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
        self.disk_usage_using(only, cancel, true)
    }

    /// [`Self::disk_usage`], from a bitmap only when `bitmaps` allows.
    fn disk_usage_using(
        &self,
        only: Option<&[String]>,
        cancel: Option<&CancelToken>,
        bitmaps: bool,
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
        if bitmaps && self.has_bitmap() {
            match self.disk_usage_from_bitmap(&branches, &stashes, only.is_none(), cancel) {
                Ok(mut usage) => {
                    usage.unmeasured = unmeasured;
                    return Ok(usage);
                }
                Err(crate::Error::Cancelled) => return Err(crate::Error::Cancelled),
                // Walked the long way instead.
                Err(_) => {}
            }
        }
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

    /// Whether a reachability bitmap can answer: one in this repository's
    /// own packs, and no objects borrowed from elsewhere (alternates) or
    /// left on a server (a partial clone), which it wouldn't cover.
    fn has_bitmap(&self) -> bool {
        let git = self.git();
        let path = |name: &str| {
            git.run(
                &git.command(["rev-parse", "--git-path", name])
                    .cwd(self.root()),
            )
            .ok()
            .map(|output| self.root().join(output.stdout_lossy().trim()))
        };
        let Some(packs) = path("objects/pack") else {
            return false;
        };
        // Sizes of objects outside the bitmap's pack come from whichever
        // copy Git finds first, which can differ between two runs when two
        // other packs both hold them: so at most one other pack (such as
        // the cruft pack Optimize leaves).
        let Ok(entries) = std::fs::read_dir(&packs) else {
            return false;
        };
        let files: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        let has =
            |path: &PathBuf, extension: &str| path.extension().is_some_and(|e| e == extension);
        let bitmaps = files.iter().filter(|path| has(path, "bitmap")).count();
        let unmapped = files
            .iter()
            .filter(|path| has(path, "pack"))
            .filter(|pack| !pack.with_extension("bitmap").exists())
            .count();
        bitmaps > 0
            && unmapped <= 1
            && path("objects/info/alternates").is_some_and(|alternates| !alternates.exists())
            && !self.is_partial().unwrap_or(true)
            // Git ignores bitmaps in a shallow clone.
            && !self.is_shallow().unwrap_or(true)
    }

    /// [`Self::disk_usage`] from a bitmap: each group's room is what
    /// everything reaches less what everything but the group reaches.
    /// Sizes without negatives are exact however much the bitmap covers
    /// (negatives without one only trim at the boundary); with it, each is
    /// quick. As the long way, what the reflog shares with a branch or the
    /// stashes stays theirs.
    ///
    /// # Errors
    /// When the bitmap is too stale to be quick: the long way is cheaper.
    fn disk_usage_from_bitmap(
        &self,
        branches: &[&str],
        stashes: &[OsString],
        reflog: bool,
        cancel: Option<&CancelToken>,
    ) -> Result<DiskUsage> {
        let git = self.git();
        let measure = |refs: Vec<OsString>, with_stashes: bool| -> Result<u64> {
            let mut args: Vec<OsString> = [
                "rev-list",
                "--objects",
                "--disk-usage",
                "--use-bitmap-index",
            ]
            .map(OsString::from)
            .to_vec();
            args.extend(refs);
            if with_stashes {
                args.extend(stashes.iter().cloned());
            }
            let mut command = git
                .command(args)
                .env("GIT_NO_LAZY_FETCH", "1")
                .cwd(self.root());
            if let Some(cancel) = cancel {
                command = command.cancel(cancel.clone());
            }
            git.run(&command)?
                .stdout_lossy()
                .trim()
                .parse::<u64>()
                .map_err(|_| crate::Error::Refused("Git didn't say how much room.".to_owned()))
        };
        let started = Instant::now();
        let mut runs: u32 = 0;
        // Gives up for the long way once the sizes take too long: a bitmap
        // much older than the refs makes each one a walk.
        let mut in_time = || {
            runs += 1;
            if started.elapsed() > STALE_BITMAP + STALE_BITMAP_EACH * runs {
                Err(crate::Error::Refused(
                    "The bitmap is too old to help.".to_owned(),
                ))
            } else {
                Ok(())
            }
        };
        let total = measure(vec!["--all".into()], true)?;
        in_time()?;
        let mut usage = DiskUsage::default();
        for name in branches {
            in_time()?;
            let bytes = match measure(
                vec![format!("--exclude={name}").into(), "--all".into()],
                true,
            ) {
                Ok(rest) => total.saturating_sub(rest),
                Err(crate::Error::Cancelled) => return Err(crate::Error::Cancelled),
                // Left out, as the long way leaves out a branch it can't walk.
                Err(_) => continue,
            };
            if bytes > 0 {
                usage.branches.push(BranchUsage {
                    name: name.trim_start_matches("refs/heads/").to_owned(),
                    bytes,
                });
            }
        }
        if !stashes.is_empty() {
            // Without the stash ref and its older entries.
            let rest = measure(vec!["--exclude=refs/stash".into(), "--all".into()], false)?;
            usage.stashes = total.saturating_sub(rest);
        }
        if reflog {
            usage.reflog_only =
                measure(vec!["--reflog".into(), "--all".into()], true)?.saturating_sub(total);
        }
        usage
            .branches
            .sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
        Ok(usage)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::{Git, Repository};

    fn git(root: &Path, args: &[&str]) {
        let mut full = vec![
            "-c",
            "user.name=Ada",
            "-c",
            "user.email=ada@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ];
        full.extend_from_slice(args);
        let git = Git::locate(None).unwrap();
        git.run(&git.command(full).cwd(root)).unwrap();
    }

    fn noise(seed: u8, len: usize) -> Vec<u8> {
        let mut state = u64::from(seed) + 1;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state.to_le_bytes()[0]
            })
            .collect()
    }

    fn commit(root: &Path, name: &str, seed: u8, len: usize, message: &str) {
        std::fs::write(root.join(name), noise(seed, len)).unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", message]);
    }

    fn main_moves_on(root: &Path) {
        commit(root, "main.bin", 9, 1_000, "Main moves on");
    }

    #[test]
    fn a_bitmap_gives_what_the_long_way_does() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q"]);
        commit(root, "a.bin", 1, 20_000, "Start");
        git(root, &["switch", "-qc", "assets"]);
        commit(root, "big.bin", 2, 90_000, "Assets");
        // Built on assets: assets holds nothing alone.
        git(root, &["switch", "-qc", "stack"]);
        commit(root, "more.bin", 3, 30_000, "Stack");
        git(root, &["switch", "-q", "main"]);
        git(root, &["switch", "-qc", "picked"]);
        commit(root, "shared.bin", 4, 40_000, "Shared");
        git(root, &["switch", "-q", "main"]);
        main_moves_on(root);
        git(root, &["cherry-pick", "picked"]);
        // Two stashes, and a commit only the reflog reaches.
        std::fs::write(root.join("a.bin"), noise(5, 25_000)).unwrap();
        git(root, &["stash", "-q"]);
        std::fs::write(root.join("a.bin"), noise(6, 15_000)).unwrap();
        git(root, &["stash", "-q"]);
        commit(root, "drop.bin", 7, 35_000, "Oops");
        git(root, &["reset", "-q", "--hard", "HEAD~1"]);
        git(
            root,
            &["-c", "repack.writeBitmaps=true", "gc", "-q", "--prune=now"],
        );
        // Something new since the bitmap was written.
        git(root, &["switch", "-qc", "late"]);
        commit(root, "late.bin", 8, 12_000, "Late");
        git(root, &["switch", "-q", "main"]);
        // Every ref moves on past the bitmap, and a branch brings back a
        // file the bitmap holds: still exact.
        for (branch, seed) in [("main", 10), ("assets", 11), ("stack", 12), ("picked", 13)] {
            git(root, &["switch", "-q", branch]);
            commit(root, "moved.bin", seed, 3_000, "Move on");
        }
        git(root, &["switch", "-q", "late"]);
        // What only the reflog reached.
        std::fs::write(root.join("drop.bin"), noise(7, 35_000)).unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "Bring back the dropped file"]);
        git(root, &["switch", "-q", "main"]);
        std::fs::write(root.join("a.bin"), noise(14, 9_000)).unwrap();
        git(root, &["stash", "-q"]);

        let repository = Repository::open(&Git::locate(None).unwrap(), root).unwrap();
        assert!(repository.has_bitmap());
        let fast = repository.disk_usage_using(None, None, true).unwrap();
        let slow = repository.disk_usage_using(None, None, false).unwrap();
        assert_eq!(fast, slow);
        assert_eq!(
            fast.branches
                .iter()
                .map(|b| b.name.as_str())
                .collect::<Vec<_>>(),
            ["late", "stack", "picked", "assets"]
        );
        // The dropped file is on a branch again: only its commit is left.
        assert!(
            fast.stashes > 30_000 && fast.reflog_only < 1_000,
            "{fast:?}"
        );
        // Two other packs holding the same objects: the long way.
        for (level, tip) in [("0", "late\n"), ("9", "late~1\n")] {
            let git_bin = Git::locate(None).unwrap();
            git_bin
                .run(
                    &git_bin
                        .command([
                            "pack-objects",
                            "-q",
                            "--revs",
                            &format!("--compression={level}"),
                            ".git/objects/pack/pack",
                        ])
                        .cwd(root)
                        .stdin(tip),
                )
                .unwrap();
        }
        assert!(!repository.has_bitmap());
        let names = ["picked".to_owned()];
        assert_eq!(
            repository
                .disk_usage_using(Some(&names), None, true)
                .unwrap(),
            repository
                .disk_usage_using(Some(&names), None, false)
                .unwrap()
        );
    }
}

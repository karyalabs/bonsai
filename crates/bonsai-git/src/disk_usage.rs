//! Where a repository's room goes: what each branch alone holds, what
//! stashes hold, and what only undo and reflogs still reach, measured with
//! `git rev-list --disk-usage` (Git 2.31).

use std::ffi::OsString;

use crate::{CancelToken, Error, Repository, Result};

/// At most this many branches are measured, in name order.
const MAX_BRANCHES: usize = 200;

/// Room, in bytes on disk, that only some refs reach.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiskUsage {
    /// Each local branch (but the current one) with room no other ref
    /// reaches, biggest first.
    pub branches: Vec<BranchUsage>,
    /// Branches left unmeasured, past the cap.
    pub unmeasured: usize,
    /// What only stashes hold.
    pub stashes: u64,
    /// What only reflogs, and so Bonsai's undo, still reach.
    pub undo_only: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchUsage {
    pub name: String,
    pub bytes: u64,
}

impl Repository {
    /// The room `positive` revisions take that `negative` ones don't:
    /// objects on disk, packed sizes as stored.
    fn disk_usage_of(
        &self,
        positive: &[OsString],
        negative: &[OsString],
        cancel: Option<&CancelToken>,
    ) -> Result<u64> {
        if positive.is_empty() {
            return Ok(0);
        }
        let mut args: Vec<OsString> = [
            "rev-list",
            "--objects",
            "--disk-usage",
            "--missing=allow-any",
        ]
        .map(OsString::from)
        .to_vec();
        args.extend(positive.iter().cloned());
        args.extend(negative.iter().cloned());
        let mut command = self
            .git()
            .command(args)
            .env("GIT_NO_LAZY_FETCH", "1")
            .cwd(self.root());
        if let Some(cancel) = cancel {
            command = command.cancel(cancel.clone());
        }
        let output = self.git().run(&command)?;
        output
            .stdout_lossy()
            .trim()
            .parse()
            .map_err(|_| Error::Refused("Git didn't say how much room the objects take.".into()))
    }

    /// Where the room goes: see [`DiskUsage`].
    ///
    /// # Errors
    /// When Git can't walk the history, or `cancel` stops it.
    pub fn disk_usage(&self, cancel: Option<&CancelToken>) -> Result<DiskUsage> {
        let git = self.git();
        let heads = git.run(
            &git.command(["for-each-ref", "--format=%(HEAD)%(refname)", "refs/heads"])
                .cwd(self.root()),
        )?;
        let heads = heads.stdout_lossy();
        let branches: Vec<&str> = heads
            .lines()
            .filter(|line| !line.starts_with('*'))
            .map(|line| line.trim_start_matches(' '))
            .collect();
        let stashes = git.run_unchecked(
            &git.command(["log", "-g", "--format=%H", "refs/stash"])
                .cwd(self.root()),
        )?;
        let stashes: Vec<OsString> = if stashes.status.success() {
            stashes.stdout_lossy().lines().map(OsString::from).collect()
        } else {
            Vec::new()
        };
        let not = |more: &[&str]| -> Vec<OsString> {
            let mut args = vec![OsString::from("--not")];
            args.extend(more.iter().map(OsString::from));
            args
        };

        let mut usage = DiskUsage {
            unmeasured: branches.len().saturating_sub(MAX_BRANCHES),
            ..DiskUsage::default()
        };
        for name in branches.iter().take(MAX_BRANCHES) {
            let exclude = format!("--exclude={name}");
            let bytes =
                self.disk_usage_of(&[OsString::from(*name)], &not(&[&exclude, "--all"]), cancel)?;
            if bytes > 0 {
                usage.branches.push(BranchUsage {
                    name: name.trim_start_matches("refs/heads/").to_owned(),
                    bytes,
                });
            }
        }
        usage
            .branches
            .sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
        usage.stashes =
            self.disk_usage_of(&stashes, &not(&["--exclude=refs/stash", "--all"]), cancel)?;
        // Reflogs, less what refs and stashes already hold.
        let mut negative = not(&["--all"]);
        negative.extend(stashes.iter().cloned());
        usage.undo_only = self.disk_usage_of(&[OsString::from("--reflog")], &negative, cancel)?;
        Ok(usage)
    }
}

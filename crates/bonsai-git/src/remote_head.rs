//! A remote's default branch, `refs/remotes/<remote>/HEAD`: keeping it
//! current after a fetch, and noticing when a remote renamed it, as when
//! a host moves from `master` to `main`.

use crate::{Error, Repository, Result, Snapshot};

/// A local branch left tracking a remote's old default branch: the remote
/// renamed it, so the upstream is gone and the remote's HEAD names another
/// branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefaultMoved {
    /// The local branch, such as `master`.
    pub branch: String,
    pub remote: String,
    /// The branch it tracked on the remote, now gone.
    pub old: String,
    /// The remote's default branch now, such as `main`.
    pub new: String,
}

impl DefaultMoved {
    /// Whether following takes the new name too: only when the local
    /// branch had the old default's name and the new one is free.
    #[must_use]
    pub fn renames(&self) -> bool {
        self.branch == self.old
    }

    /// What following does, for a button or an operation's name.
    #[must_use]
    pub fn action(&self) -> String {
        if self.renames() {
            format!(
                "Rename {} to {} and track {}/{}",
                self.branch, self.new, self.remote, self.new
            )
        } else {
            format!("Track {}/{} from {}", self.remote, self.new, self.branch)
        }
    }
}

/// The local branches that still track a default branch their remote has
/// since renamed. A branch whose new name is already taken locally is left
/// out: there is nothing to rename it to.
#[must_use]
pub fn defaults_moved(snapshot: &Snapshot) -> Vec<DefaultMoved> {
    snapshot
        .branches
        .iter()
        .filter_map(|branch| {
            let upstream = branch.upstream.as_ref().filter(|u| u.gone)?;
            let (remote, old) = snapshot
                .remotes
                .iter()
                .filter_map(|r| {
                    let old = upstream.name.strip_prefix(&r.name)?.strip_prefix('/')?;
                    Some((r.name.as_str(), old))
                })
                // `a/b` could be remote `a` or `a/b`: the longest wins, as in Git.
                .max_by_key(|(remote, _)| remote.len())?;
            let new = snapshot.remote_heads.get(remote)?;
            let exists = snapshot
                .remote_branches
                .iter()
                .any(|r| r.remote == remote && &r.name == new);
            let moved = DefaultMoved {
                branch: branch.name.clone(),
                remote: remote.to_owned(),
                old: old.to_owned(),
                new: new.clone(),
            };
            let taken = moved.renames() && snapshot.branches.iter().any(|b| &b.name == new);
            (new != old && exists && !taken).then_some(moved)
        })
        .collect()
}

impl Repository {
    /// The branch `refs/remotes/<remote>/HEAD` points at, when it points at
    /// one that is there.
    fn remote_head(&self, remote: &str) -> Option<String> {
        let git = self.git();
        let target = git
            .run(
                &git.command([
                    "symbolic-ref",
                    "--quiet",
                    &format!("refs/remotes/{remote}/HEAD"),
                ])
                .cwd(self.root()),
            )
            .ok()?
            .stdout_lossy()
            .trim()
            .to_owned();
        git.run(
            &git.command(["rev-parse", "--quiet", "--verify", &target])
                .cwd(self.root()),
        )
        .ok()?;
        target
            .strip_prefix(&format!("refs/remotes/{remote}/"))
            .map(str::to_owned)
    }

    /// After a fetch: asks each remote whose HEAD is missing, or points at
    /// a branch that's gone, which branch is its default now. Only those
    /// cost a trip to the remote. Failures are left alone: the fetch
    /// itself went through.
    pub(crate) fn refresh_remote_heads(&self, remote: Option<&str>) {
        let remotes: Vec<String> = match remote {
            Some(remote) => vec![remote.to_owned()],
            None => self.fetched_by_all(),
        };
        for remote in remotes {
            if self.remote_head(&remote).is_none() {
                let _ = self.ask_remote_head(&remote);
            }
        }
    }

    /// The remotes `git fetch --all` fetches: all but those marked
    /// `skipFetchAll`, and not bundle files Bonsai fetched from.
    fn fetched_by_all(&self) -> Vec<String> {
        let git = self.git();
        let list = |args: &[&str]| -> Vec<String> {
            git.run_unchecked(&git.command(args.iter().copied()).cwd(self.root()))
                .map_or_default(|output| output.stdout_lossy().lines().map(str::to_owned).collect())
        };
        let skipped: Vec<String> = list(&[
            "config",
            "--get-regexp",
            r"^remote\..*\.(skipfetchall|bonsaibundle)$",
        ])
        .into_iter()
        .filter_map(|line| {
            let (key, value) = line.split_once(' ')?;
            let truthy = matches!(value.trim(), "true" | "yes" | "on" | "1");
            let name = key.strip_prefix("remote.")?;
            let name = name
                .strip_suffix(".skipfetchall")
                .or_else(|| name.strip_suffix(".bonsaibundle"))?;
            truthy.then(|| name.to_owned())
        })
        .collect();
        list(&["remote"])
            .into_iter()
            .filter(|remote| !skipped.contains(remote))
            .collect()
    }

    fn ask_remote_head(&self, remote: &str) -> Result<()> {
        self.git().run(
            &self
                .git()
                .command(["remote", "set-head", remote, "--auto"])
                .cwd(self.root()),
        )?;
        Ok(())
    }

    /// Asks `remote` which branch is its default and points
    /// `refs/remotes/<remote>/HEAD` there. Returns that branch.
    ///
    /// # Errors
    /// When the remote can't be reached or has no default branch.
    pub fn update_remote_head(&self, remote: &str) -> Result<String> {
        self.ask_remote_head(remote)?;
        self.remote_head(remote)
            .ok_or_else(|| Error::Refused(format!("{remote} has no default branch.")))
    }

    /// Follows a remote's renamed default branch: renames the local branch
    /// to the new name when it had the old one, and tracks the new branch.
    /// Checks again first, since the branches may have moved on.
    ///
    /// # Errors
    /// When things changed since, or Git can't rename the branch.
    pub fn follow_default_branch(&self, moved: &DefaultMoved) -> Result<()> {
        let exists = |name: &str| {
            self.git()
                .run(
                    &self
                        .git()
                        .command(["rev-parse", "--quiet", "--verify", name])
                        .cwd(self.root()),
                )
                .is_ok()
        };
        let upstream = self
            .git()
            .run_unchecked(
                &self
                    .git()
                    .command([
                        "for-each-ref",
                        "--format=%(upstream)",
                        &format!("refs/heads/{}", moved.branch),
                    ])
                    .cwd(self.root()),
            )?
            .stdout_lossy()
            .trim()
            .to_owned();
        if upstream != format!("refs/remotes/{}/{}", moved.remote, moved.old) || exists(&upstream) {
            return Err(Error::Refused(format!(
                "{} no longer tracks a branch {} took away.",
                moved.branch, moved.remote
            )));
        }
        let new = format!("refs/remotes/{}/{}", moved.remote, moved.new);
        if !exists(&new) {
            return Err(Error::Refused(format!(
                "{}/{} isn't there. Fetch {} and try again.",
                moved.remote, moved.new, moved.remote
            )));
        }
        let mut name = moved.branch.as_str();
        if moved.renames() {
            if exists(&format!("refs/heads/{}", moved.new)) {
                return Err(Error::Refused(format!(
                    "There is already a branch called {}.",
                    moved.new
                )));
            }
            self.rename_branch(&moved.branch, &moved.new)?;
            name = &moved.new;
        }
        self.git().run(
            &self
                .git()
                .command([
                    "branch",
                    &format!("--set-upstream-to={}/{}", moved.remote, moved.new),
                    "--",
                    name,
                ])
                .cwd(self.root()),
        )?;
        Ok(())
    }
}

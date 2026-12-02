//! Where a commit has got to: the first release that includes it and the
//! branches that contain it.

use crate::{Oid, Repository, Result};

/// The releases and branches that contain a commit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommitReach {
    /// The oldest tag that contains the commit.
    pub first_tag: Option<String>,
    /// Whether the repository has any tags, so a commit without
    /// `first_tag` is one that hasn't been released yet.
    pub has_tags: bool,
    /// Local branches that contain the commit.
    pub branches: Vec<String>,
    /// Remote-tracking branches that contain the commit, such as
    /// `origin/main`.
    pub remote_branches: Vec<String>,
}

impl Repository {
    /// Reads which tags and branches contain `oid`.
    ///
    /// # Errors
    /// When Git can't read the repository's refs.
    pub fn commit_reach(&self, oid: &Oid) -> Result<CommitReach> {
        let git = self.git();
        let refs = git.run(
            &git.command([
                "for-each-ref",
                "--format=%(refname)",
                "--contains",
                oid.as_str(),
                "refs/heads",
                "refs/remotes",
            ])
            .cwd(self.root()),
        )?;
        let mut reach = CommitReach::default();
        for name in refs.stdout_lossy().lines() {
            if let Some(branch) = name.strip_prefix("refs/heads/") {
                reach.branches.push(branch.to_owned());
            } else if let Some(branch) = name.strip_prefix("refs/remotes/")
                && !branch.ends_with("/HEAD")
            {
                reach.remote_branches.push(branch.to_owned());
            }
        }
        let tags = git.run(
            &git.command([
                "for-each-ref",
                "--count=1",
                "--sort=creatordate",
                "--format=%(refname:strip=2)",
                "--contains",
                oid.as_str(),
                "refs/tags",
            ])
            .cwd(self.root()),
        )?;
        reach.first_tag = tags
            .stdout_lossy()
            .lines()
            .next()
            .map(str::to_owned)
            .filter(|tag| !tag.is_empty());
        reach.has_tags = reach.first_tag.is_some() || {
            let any = git.run(
                &git.command(["for-each-ref", "--count=1", "--format=x", "refs/tags"])
                    .cwd(self.root()),
            )?;
            !any.stdout_lossy().trim().is_empty()
        };
        Ok(reach)
    }
}

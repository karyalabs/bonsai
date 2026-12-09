//! Copying a whole repository to another remote, such as when moving to a
//! new host: every branch and tag, never deleting or overwriting anything
//! there (`git push --mirror` would delete what the new remote has that
//! this repository doesn't, and force every ref).

use std::{collections::BTreeSet, ffi::OsString};

use crate::{
    CancelToken, Error, Repository, Result,
    sync::{Progress, with_progress},
};

/// Refs pushed per `git push`, so thousands stay under the argument limit
/// and each push's report fits what Bonsai keeps of its output.
const BATCH: usize = 100;

/// What [`Repository::copy_to_remote`] would push.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CopyPlan {
    /// Local branches, by name.
    pub branches: Vec<String>,
    /// Branches only on the other remote, by name there: pushed from its
    /// remote-tracking branches, so they come along without checking them
    /// out.
    pub remote_only: Vec<String>,
    /// Local branches the other remote has moved on from: pushed as the
    /// other remote has them, so the copy isn't out of date.
    pub behind: Vec<String>,
    pub tags: Vec<String>,
    /// Git notes refs (`refs/notes/*`), copied with the tags.
    pub notes: Vec<String>,
    /// Whether Git LFS files are pushed too.
    pub lfs: bool,
}

impl CopyPlan {
    /// How many branches the copy pushes.
    #[must_use]
    pub fn branch_count(&self) -> usize {
        self.branches.len() + self.remote_only.len()
    }
}

impl Repository {
    fn copy_names(&self, prefix: &str) -> Result<Vec<String>> {
        let git = self.git();
        let output = git.run(
            &git.command(["for-each-ref", "--format=%(refname)", prefix])
                .cwd(self.root()),
        )?;
        Ok(output
            .stdout_lossy()
            .lines()
            .filter_map(|line| line.strip_prefix(prefix))
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect())
    }

    /// What copying everything to `target` would push: the local branches,
    /// the branches only `from` has (when given), and the tags.
    ///
    /// # Errors
    /// When `target` or `from` isn't a remote here, or they're the same.
    pub fn copy_plan(&self, target: &str, from: Option<&str>, tags: bool) -> Result<CopyPlan> {
        let git = self.git();
        let remotes: Vec<String> = git
            .run(&git.command(["remote"]).cwd(self.root()))?
            .stdout_lossy()
            .lines()
            .map(str::to_owned)
            .collect();
        if !remotes.iter().any(|r| r == target) {
            return Err(Error::Refused(format!("{target} isn't a remote here.")));
        }
        if let Some(from) = from {
            if from == target {
                return Err(Error::Refused(
                    "Copy from another remote than the one you copy to.".to_owned(),
                ));
            }
            if !remotes.iter().any(|r| r == from) {
                return Err(Error::Refused(format!("{from} isn't a remote here.")));
            }
        }
        let branches = self.copy_names("refs/heads/")?;
        let local: BTreeSet<&str> = branches.iter().map(String::as_str).collect();
        let mut behind = Vec::new();
        if let Some(from) = from {
            for name in &branches {
                let theirs = format!("refs/remotes/{from}/{name}");
                let ours = format!("refs/heads/{name}");
                let differs = git
                    .run(
                        &git.command(["rev-parse", "--verify", "-q", &theirs])
                            .cwd(self.root()),
                    )
                    .is_ok_and(|o| {
                        let theirs = o.stdout_lossy();
                        git.run(&git.command(["rev-parse", &ours]).cwd(self.root()))
                            .is_ok_and(|ours| ours.stdout_lossy() != theirs)
                    });
                if differs
                    && git
                        .run(
                            &git.command(["merge-base", "--is-ancestor", &ours, &theirs])
                                .cwd(self.root()),
                        )
                        .is_ok()
                {
                    behind.push(name.clone());
                }
            }
        }
        let remote_only = match from {
            Some(from) => self
                .copy_names(&format!("refs/remotes/{from}/"))?
                .into_iter()
                .filter(|name| name != "HEAD" && !local.contains(name.as_str()))
                .collect(),
            None => Vec::new(),
        };
        let (tags, notes) = if tags {
            (
                self.copy_names("refs/tags/")?,
                self.copy_names("refs/notes/")?,
            )
        } else {
            (Vec::new(), Vec::new())
        };
        let common = git
            .run(
                &git.command(["rev-parse", "--path-format=absolute", "--git-common-dir"])
                    .cwd(self.root()),
            )?
            .stdout_lossy()
            .trim()
            .to_owned();
        let lfs = (std::path::Path::new(&common).join("lfs/objects").is_dir()
            || self.lfs_tracked().is_ok_and(|p| !p.is_empty()))
            && self.lfs_version().is_some();
        Ok(CopyPlan {
            branches,
            remote_only,
            behind,
            tags,
            notes,
            lfs,
        })
    }

    /// Fetches `from` (when given), then pushes everything
    /// [`Self::copy_plan`] lists to `target`, branch for branch and tag for
    /// tag, then the Git LFS files of every ref when the repository uses
    /// LFS. Nothing there is deleted or forced: a branch or tag that
    /// differs there is left as it is, and the copy fails naming them once
    /// the rest is pushed.
    ///
    /// # Errors
    /// When a remote can't be reached, or refuses some refs.
    pub fn copy_to_remote(
        &self,
        target: &str,
        from: Option<&str>,
        tags: bool,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<CopyPlan> {
        // Up to date first, so the copy isn't of an old state.
        if let Some(from) = from {
            let args: Vec<OsString> = vec![
                "fetch".into(),
                "--progress".into(),
                "--".into(),
                from.into(),
            ];
            self.network(args, progress.clone(), cancel.clone())?;
        }
        let plan = self.copy_plan(target, from, tags)?;
        // The LFS pre-push hook needs every file the pushed commits name,
        // including those of branches never checked out here.
        if plan.lfs
            && let Some(from) = from
        {
            let args: Vec<OsString> =
                vec!["lfs".into(), "fetch".into(), "--all".into(), from.into()];
            self.network(args, None, cancel.clone())?;
        }
        let mut refspecs: Vec<String> = plan
            .branches
            .iter()
            .map(|name| match from {
                Some(from) if plan.behind.contains(name) => {
                    format!("refs/remotes/{from}/{name}:refs/heads/{name}")
                }
                _ => format!("refs/heads/{name}:refs/heads/{name}"),
            })
            .collect();
        if let Some(from) = from {
            refspecs.extend(
                plan.remote_only
                    .iter()
                    .map(|name| format!("refs/remotes/{from}/{name}:refs/heads/{name}")),
            );
        }
        refspecs.extend(
            plan.tags
                .iter()
                .map(|name| format!("refs/tags/{name}:refs/tags/{name}")),
        );
        refspecs.extend(
            plan.notes
                .iter()
                .map(|name| format!("refs/notes/{name}:refs/notes/{name}")),
        );
        if refspecs.is_empty() {
            return Err(Error::Refused("There's nothing to copy yet.".to_owned()));
        }
        // Every batch runs, so one refused branch doesn't keep the rest
        // back; what was refused is named at the end.
        let git = self.git();
        let mut rejected: Vec<String> = Vec::new();
        let mut failure = None;
        for batch in refspecs.chunks(BATCH) {
            // A remote set up as a mirror would make this a --mirror push,
            // and push settings meant for the old host stay out of it.
            let mut args: Vec<OsString> = vec![
                "-c".into(),
                format!("remote.{target}.mirror=false").into(),
                "push".into(),
                "--progress".into(),
                "--porcelain".into(),
                "--no-follow-tags".into(),
                "--no-signed".into(),
                "--recurse-submodules=no".into(),
                "--".into(),
                target.into(),
            ];
            args.extend(batch.iter().map(OsString::from));
            let command = with_progress(
                git.command(args).cwd(self.root()),
                progress.clone(),
                cancel.clone(),
            );
            match git.run(&command) {
                Ok(_) => {}
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(Error::Failed { record }) => {
                    let refused: Vec<String> = record
                        .stdout
                        .lines()
                        .filter(|line| line.starts_with('!'))
                        .filter_map(|line| line.split('\t').nth(1))
                        .filter_map(|spec| spec.rsplit_once(':'))
                        .map(|(_, to)| {
                            to.trim_start_matches("refs/heads/")
                                .trim_start_matches("refs/")
                                .to_owned()
                        })
                        .collect();
                    if refused.is_empty() {
                        failure.get_or_insert(Error::Failed { record });
                    } else {
                        rejected.extend(refused);
                    }
                }
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }
        if plan.lfs {
            let args: Vec<OsString> =
                vec!["lfs".into(), "push".into(), "--all".into(), target.into()];
            if let Err(error) = self.network(args, None, cancel) {
                failure.get_or_insert(error);
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        if !rejected.is_empty() {
            let shown: Vec<&str> = rejected.iter().take(5).map(String::as_str).collect();
            let more = rejected.len().saturating_sub(shown.len());
            return Err(Error::Refused(format!(
                "Everything else is on {target}, but {}{} differ there, so they were left as they are.",
                shown.join(", "),
                if more > 0 {
                    format!(" and {more} more")
                } else {
                    String::new()
                }
            )));
        }
        Ok(plan)
    }
}

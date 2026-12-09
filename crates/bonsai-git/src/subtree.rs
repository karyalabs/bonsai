//! Subtrees: another repository's files kept in a folder of this one, with
//! its history merged in, pulled and pushed with `git subtree`.

use std::ffi::OsString;

use crate::{CancelToken, Error, Progress, Repository, Result, sync::with_progress};

/// A folder that holds another repository's files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Subtree {
    /// The folder, relative to the repository's root, with `/` between
    /// its parts.
    pub prefix: String,
    /// Where it was added from, when Bonsai added it or was told.
    pub repository: Option<String>,
    /// The branch it follows there.
    pub branch: Option<String>,
}

/// What to do with a subtree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtreeAction {
    /// Bring a repository into a new folder.
    Add,
    /// Merge in what is new in the repository.
    Pull,
    /// Send this repository's changes to the folder back to it.
    Push,
}

/// The config section Bonsai keeps a subtree's repository and branch in,
/// as Git keeps neither.
const SECTION: &str = "bonsai-subtree";

/// Reads `git-subtree-dir: <prefix>` trailers from commit messages, newest
/// first, each folder once.
#[must_use]
pub fn parse_subtree_dirs(log: &str) -> Vec<String> {
    let mut dirs: Vec<String> = Vec::new();
    for line in log.lines() {
        if let Some(dir) = line.trim().strip_prefix("git-subtree-dir:") {
            let dir = dir.trim().trim_matches('/').to_owned();
            if !dir.is_empty() && !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    dirs
}

/// Why `prefix` can't be a subtree's folder, if it can't.
#[must_use]
pub fn subtree_prefix_problem(prefix: &str) -> Option<&'static str> {
    let prefix = prefix.trim().trim_matches('/');
    if prefix.is_empty() {
        return Some("Choose a folder.");
    }
    if prefix
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == ".." || part == ".git")
    {
        return Some("The folder must be a plain path inside the repository.");
    }
    if prefix.chars().any(char::is_control) {
        return Some("The folder can't hold a line break.");
    }
    // Git would read it as an option and stop halfway through an add.
    if prefix.starts_with('-') {
        return Some("The folder's name can't start with a dash.");
    }
    None
}

impl Repository {
    /// Whether this Git has `git subtree`, which some installs leave out.
    #[must_use]
    pub fn has_subtree(&self) -> bool {
        self.git()
            .run_unchecked(&self.git().command(["subtree", "-h"]).cwd(self.root()))
            .is_ok_and(|output| {
                let text = format!(
                    "{}{}",
                    output.stdout_lossy(),
                    String::from_utf8_lossy(&output.stderr)
                );
                text.contains("git subtree add")
            })
    }

    /// The subtrees whose folders are still here, found from the merge
    /// messages `git subtree` writes, with the repository and branch Bonsai
    /// remembers for each.
    ///
    /// # Errors
    /// When Git fails.
    pub fn subtrees(&self) -> Result<Vec<Subtree>> {
        let log = self.git().run_unchecked(
            &self
                .git()
                .command(["log", "--format=%B", "--grep=^git-subtree-dir:", "HEAD"])
                .cwd(self.root()),
        )?;
        let mut found = Vec::new();
        for prefix in parse_subtree_dirs(&log.stdout_lossy()) {
            if !self.root().join(&prefix).is_dir() {
                continue;
            }
            let read = |key: &str| self.subtree_config(&prefix, key);
            found.push(Subtree {
                repository: read("repository"),
                branch: read("branch"),
                prefix,
            });
        }
        found.sort_by(|a, b| a.prefix.cmp(&b.prefix));
        Ok(found)
    }

    fn subtree_config(&self, prefix: &str, key: &str) -> Option<String> {
        let name = format!("{SECTION}.{prefix}.{key}");
        self.git()
            .run_unchecked(
                &self
                    .git()
                    .command(["config", "--local", "--get", &name])
                    .cwd(self.root()),
            )
            .ok()
            .filter(|output| output.status.success())
            .map(|output| output.stdout_lossy().trim().to_owned())
            .filter(|value| !value.is_empty())
    }

    /// Adds, pulls or pushes the subtree in `prefix`, from or to `branch`
    /// of `repository` (a URL or a remote's name). `squash` folds the
    /// other repository's history into one commit on Add and Pull.
    /// Remembers the repository and branch for next time.
    ///
    /// # Errors
    /// When `git subtree` is missing, the folder is unusable or (for Add)
    /// taken, the work tree has changes, or Git fails.
    #[allow(clippy::too_many_arguments)]
    pub fn subtree(
        &self,
        action: SubtreeAction,
        prefix: &str,
        repository: &str,
        branch: &str,
        squash: bool,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        let prefix = prefix.trim().trim_matches('/');
        let (repository, branch) = (repository.trim(), branch.trim());
        if let Some(problem) = subtree_prefix_problem(prefix) {
            return Err(Error::Refused(problem.to_owned()));
        }
        if repository.is_empty() || branch.is_empty() {
            return Err(Error::Refused(
                "Name the repository and the branch to use.".to_owned(),
            ));
        }
        // A leading + would make a push a force push, and a : would push
        // somewhere else.
        if [repository, branch]
            .iter()
            .any(|value| value.starts_with('-') || value.chars().any(char::is_control))
            || branch.starts_with('+')
            || branch.contains(':')
            || !crate::is_valid_ref_name(branch)
        {
            return Err(Error::Refused(
                "The repository or branch name isn't one Git can use.".to_owned(),
            ));
        }
        if !self.has_subtree() {
            return Err(Error::Refused(
                "This Git has no git subtree. Install Git from git-scm.com or Homebrew, which include it.".to_owned(),
            ));
        }
        let exists = self.root().join(prefix).exists();
        match action {
            SubtreeAction::Add if exists => {
                return Err(Error::Refused(format!(
                    "{prefix} already exists. Choose a new folder for the subtree."
                )));
            }
            SubtreeAction::Pull | SubtreeAction::Push if !exists => {
                return Err(Error::Refused(format!("There is no folder {prefix}.")));
            }
            _ => {}
        }
        if action != SubtreeAction::Push && self.has_uncommitted_changes()? {
            return Err(Error::Refused(
                "Commit or stash your changes first: the subtree comes in as a commit of its own."
                    .to_owned(),
            ));
        }
        let verb = match action {
            SubtreeAction::Add => "add",
            SubtreeAction::Pull => "pull",
            SubtreeAction::Push => "push",
        };
        let mut args: Vec<OsString> = vec![
            "subtree".into(),
            verb.into(),
            format!("--prefix={prefix}").into(),
        ];
        if squash && action != SubtreeAction::Push {
            args.push("--squash".into());
        }
        if action != SubtreeAction::Push {
            // Git's own merge message, with no editor to open.
            args.push("-m".into());
            args.push(
                match action {
                    SubtreeAction::Add => format!("Add {prefix} from {repository} {branch}"),
                    _ => format!("Pull {prefix} from {repository} {branch}"),
                }
                .into(),
            );
        }
        args.push(repository.into());
        args.push(branch.into());
        let command = with_progress(
            self.git()
                .command(args)
                .cwd(self.root())
                .env("GIT_EDITOR", "true"),
            progress,
            cancel,
        );
        self.git().run(&command)?;
        for (key, value) in [("repository", repository), ("branch", branch)] {
            self.set_local_config(&format!("{SECTION}.{prefix}.{key}"), Some(value))?;
        }
        Ok(())
    }

    fn has_uncommitted_changes(&self) -> Result<bool> {
        let output = self.git().run(
            &self
                .git()
                .command(["status", "--porcelain", "--untracked-files=no"])
                .cwd(self.root()),
        )?;
        Ok(!output.stdout.is_empty())
    }
}

/// The folder for a repository's subtree: its name, without `.git`.
#[must_use]
pub fn subtree_folder_for(repository: &str) -> String {
    let name = repository
        .trim()
        .trim_end_matches('/')
        .rsplit(['/', ':', '\\'])
        .next()
        .unwrap_or_default();
    name.strip_suffix(".git").unwrap_or(name).to_owned()
}

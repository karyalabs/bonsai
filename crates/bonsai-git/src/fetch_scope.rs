//! Which of a remote's branches Fetch brings in (`remote.<name>.fetch`,
//! as `git remote set-branches` sets it). A huge repository, or one cloned
//! with `--single-branch`, may fetch only some; this reads and changes
//! that choice, keeping any refspecs Bonsai doesn't understand.

use std::{collections::BTreeSet, fmt::Write as _};

use crate::{Error, Repository, Result};

/// What Fetch brings in from one remote.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FetchScope {
    /// Every branch (`refs/heads/*`).
    pub all: bool,
    /// The branches fetched one by one, when not all.
    pub chosen: Vec<String>,
    /// Branches the remote has (or, when it can't be reached, the ones
    /// this clone has copies of), sorted.
    pub available: Vec<String>,
    /// Whether `available` came from the remote itself.
    pub listed_by_remote: bool,
    /// Other fetch lines, such as pull request refs, left as they are.
    pub other: Vec<String>,
}

impl FetchScope {
    /// How Fetch is set up, in a few words, such as "All branches".
    #[must_use]
    pub fn summary(&self) -> String {
        match (self.all, self.chosen.as_slice()) {
            (true, _) => "All branches".to_owned(),
            (false, []) => "No branches".to_owned(),
            (false, [one]) => format!("Only {one}"),
            (false, chosen) => format!("{} branches", chosen.len()),
        }
    }
}

/// What a standard fetch line for `remote` brings in.
enum Line {
    All,
    One(String),
}

/// What a fetch line brings in, or `None` for a line that isn't the
/// standard one-branch or all-branches form.
fn standard_line(remote: &str, line: &str) -> Option<Line> {
    let (source, destination) = line.strip_prefix('+')?.split_once(':')?;
    let branch = source.strip_prefix("refs/heads/")?;
    let tracking = destination.strip_prefix(&format!("refs/remotes/{remote}/"))?;
    if branch != tracking {
        return None;
    }
    if branch == "*" {
        Some(Line::All)
    } else if branch.contains('*') {
        None
    } else {
        Some(Line::One(branch.to_owned()))
    }
}

impl Repository {
    /// The fetch lines of `remote`, in order.
    fn fetch_lines(&self, remote: &str) -> Result<Vec<String>> {
        let git = self.git();
        let output = git.run_unchecked(
            &git.command([
                "config".to_owned(),
                "--get-all".to_owned(),
                format!("remote.{remote}.fetch"),
            ])
            .cwd(self.root()),
        )?;
        Ok(output
            .stdout_lossy()
            .lines()
            .map(str::to_owned)
            .filter(|line| !line.is_empty())
            .collect())
    }

    /// Which branches Fetch brings in from `remote`, and which it could.
    /// Asks the remote for its branches; when that fails, lists the copies
    /// this clone has.
    ///
    /// # Errors
    /// When Git can't read the settings.
    pub fn fetch_scope(&self, remote: &str) -> Result<FetchScope> {
        let mut scope = FetchScope::default();
        for line in self.fetch_lines(remote)? {
            match standard_line(remote, &line) {
                Some(Line::All) => scope.all = true,
                Some(Line::One(branch)) => scope.chosen.push(branch),
                None => scope.other.push(line),
            }
        }
        let git = self.git();
        let listed = git.run(
            &git.command(["ls-remote", "--heads", "--", remote])
                .cwd(self.root())
                .timeout(std::time::Duration::from_secs(30)),
        );
        let mut available: BTreeSet<String> = BTreeSet::new();
        if let Ok(output) = listed {
            scope.listed_by_remote = true;
            available.extend(output.stdout_lossy().lines().filter_map(|line| {
                line.split('\t')
                    .nth(1)?
                    .strip_prefix("refs/heads/")
                    .map(str::to_owned)
            }));
        } else {
            let output = git.run(
                &git.command([
                    "for-each-ref".to_owned(),
                    "--format=%(refname)".to_owned(),
                    format!("refs/remotes/{remote}/"),
                ])
                .cwd(self.root()),
            )?;
            let prefix = format!("refs/remotes/{remote}/");
            available.extend(
                output
                    .stdout_lossy()
                    .lines()
                    .filter_map(|line| line.strip_prefix(&prefix))
                    .filter(|name| *name != "HEAD")
                    .map(str::to_owned),
            );
        }
        available.extend(scope.chosen.iter().cloned());
        scope.available = available.into_iter().collect();
        Ok(scope)
    }

    /// Makes Fetch bring in every branch of `remote` (`branches` is
    /// `None`) or only `branches`, keeping its other fetch lines. With
    /// `remove_others`, this clone's copies of the branches left out are
    /// deleted, since fetching would no longer update or prune them.
    ///
    /// # Errors
    /// When no branch is chosen, or Git can't change the settings.
    pub fn set_fetch_branches(
        &self,
        remote: &str,
        branches: Option<&[String]>,
        remove_others: bool,
    ) -> Result<()> {
        if branches.is_some_and(<[String]>::is_empty) {
            return Err(Error::Refused(
                "Choose at least one branch to fetch.".to_owned(),
            ));
        }
        let key = format!("remote.{remote}.fetch");
        let others: Vec<String> = self
            .fetch_lines(remote)?
            .into_iter()
            .filter(|line| standard_line(remote, line).is_none())
            .collect();
        let mut lines: Vec<String> = match branches {
            None => vec![format!("+refs/heads/*:refs/remotes/{remote}/*")],
            Some(branches) => branches
                .iter()
                .map(|branch| format!("+refs/heads/{branch}:refs/remotes/{remote}/{branch}"))
                .collect(),
        };
        lines.extend(others);
        let git = self.git();
        let cleared = git.run_unchecked(
            &git.command(["config", "--unset-all", key.as_str()])
                .cwd(self.root()),
        )?;
        // 5: there were none.
        if !cleared.status.success() && cleared.status.code() != Some(5) {
            return Err(Error::Failed {
                record: Box::new(cleared.record),
            });
        }
        for line in &lines {
            git.run(
                &git.command(["config", "--add", key.as_str(), line.as_str()])
                    .cwd(self.root()),
            )?;
        }
        let Some(branches) = branches.filter(|_| remove_others) else {
            return Ok(());
        };
        let prefix = format!("refs/remotes/{remote}/");
        let output = git.run(
            &git.command(["for-each-ref", "--format=%(refname)", prefix.as_str()])
                .cwd(self.root()),
        )?;
        let mut stdin = String::new();
        // The remote's HEAD names one of its branches: if that copy goes,
        // so does HEAD, which would otherwise point at nothing.
        let head = format!("{prefix}HEAD");
        let head_target = git.run_unchecked(
            &git.command(["symbolic-ref", "-q", head.as_str()])
                .cwd(self.root()),
        )?;
        let head_target = head_target.stdout_lossy().trim().to_owned();
        if head_target
            .strip_prefix(&prefix)
            .is_some_and(|branch| !branches.iter().any(|chosen| chosen == branch))
        {
            let _ = writeln!(stdin, "option no-deref\ndelete {head}");
        }
        for name in output.stdout_lossy().lines() {
            let Some(branch) = name.strip_prefix(&prefix) else {
                continue;
            };
            if branch != "HEAD" && !branches.iter().any(|chosen| chosen == branch) {
                let _ = writeln!(stdin, "delete {name}");
            }
        }
        if !stdin.is_empty() {
            git.run(
                &git.command(["update-ref", "--stdin"])
                    .cwd(self.root())
                    .stdin(stdin.into_bytes()),
            )?;
        }
        Ok(())
    }
}

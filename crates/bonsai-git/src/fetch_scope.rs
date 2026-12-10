//! Which of a remote's branches Fetch brings in (`remote.<name>.fetch`,
//! as `git remote set-branches` sets it). A huge repository, or one cloned
//! with `--single-branch`, may fetch only some; this reads and changes
//! that choice, keeping any refspecs Bonsai doesn't understand.

use std::collections::{BTreeSet, HashMap, HashSet};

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
    /// Chosen branches the remote no longer has: fetching one fails
    /// every Fetch, so they should be left out.
    pub gone: Vec<String>,
    /// Branches with a local branch following this clone's copy of them,
    /// which removing the copy would leave without an upstream.
    pub followed: Vec<String>,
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
/// standard one-branch or all-branches form (with or without `+`).
fn standard_line(remote: &str, line: &str) -> Option<Line> {
    let (source, destination) = line.strip_prefix('+').unwrap_or(line).split_once(':')?;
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

/// Whether a fetch line Bonsai doesn't understand also brings in
/// branches, so choosing them here wouldn't be the whole story.
fn takes_branches(line: &str) -> bool {
    let source = line
        .trim_start_matches(['+', '^'])
        .split(':')
        .next()
        .unwrap_or_default();
    source.starts_with("refs/heads/") || source == "refs/*" || source == "*"
}

impl Repository {
    /// The fetch lines of `remote`, in order: all of them, or only those
    /// in this repository's own settings.
    fn fetch_lines(&self, remote: &str, local: bool) -> Result<Vec<String>> {
        let git = self.git();
        let mut args = vec!["config".to_owned()];
        if local {
            args.push("--local".to_owned());
        }
        args.extend(["--get-all".to_owned(), format!("remote.{remote}.fetch")]);
        let output = git.run_unchecked(&git.command(args).cwd(self.root()))?;
        Ok(output
            .stdout_lossy()
            .lines()
            .map(str::to_owned)
            .filter(|line| !line.is_empty())
            .collect())
    }

    fn config_true(&self, key: &str) -> Result<bool> {
        let git = self.git();
        let output = git.run_unchecked(
            &git.command(["config", "--type=bool", "--get", key])
                .cwd(self.root()),
        )?;
        Ok(output.status.success() && output.stdout_lossy().trim() == "true")
    }

    /// Why Bonsai won't change which branches `remote` fetches, if it
    /// won't: mirrors and bundles fetch everything by design, and lines
    /// set up outside this repository or by hand can't be changed here.
    fn fetch_scope_problem(&self, remote: &str) -> Result<Option<String>> {
        if self.config_true(&format!("remote.{remote}.mirror"))? {
            return Ok(Some(format!(
                "{remote} is set up as a mirror for pushing, so its fetch settings are left as they are."
            )));
        }
        if self.config_true(&format!("remote.{remote}.bonsaiBundle"))? {
            return Ok(Some(format!(
                "{remote} is a bundle file, which brings in what it holds."
            )));
        }
        let all = self.fetch_lines(remote, false)?;
        let mut own = self.fetch_lines(remote, true)?;
        // What's left of `all` once this repository's own lines are taken
        // out: those come from global settings, includes or the like.
        let outside: Vec<&String> = all
            .iter()
            .filter(|line| {
                if let Some(index) = own.iter().position(|mine| mine == *line) {
                    own.remove(index);
                    false
                } else {
                    true
                }
            })
            .collect();
        if outside
            .iter()
            .any(|line| standard_line(remote, line).is_some() || takes_branches(line))
        {
            return Ok(Some(format!(
                "Which branches {remote} fetches is set outside this repository's own settings, so it can't be changed here."
            )));
        }
        if all
            .iter()
            .any(|line| line.trim_start_matches('+') == "refs/*:refs/*")
        {
            return Ok(Some(format!(
                "{remote} is a mirror that fetches everything, so its fetch settings are left as they are."
            )));
        }
        if all
            .iter()
            .any(|line| standard_line(remote, line).is_none() && takes_branches(line))
        {
            return Ok(Some(format!(
                "{remote}'s fetch settings were set up by hand, so they are left as they are."
            )));
        }
        Ok(None)
    }

    /// Which branches Fetch brings in from `remote`, and which it could.
    /// Asks the remote for its branches; when that fails, lists the copies
    /// this clone has.
    ///
    /// # Errors
    /// When Git can't read the settings, or they can't be changed here.
    pub fn fetch_scope(&self, remote: &str) -> Result<FetchScope> {
        if let Some(problem) = self.fetch_scope_problem(remote)? {
            return Err(Error::Refused(problem));
        }
        let mut scope = FetchScope::default();
        for line in self.fetch_lines(remote, true)? {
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
        let prefix = format!("refs/remotes/{remote}/");
        let mut available: BTreeSet<String> = BTreeSet::new();
        if let Ok(output) = listed {
            scope.listed_by_remote = true;
            available.extend(output.stdout_lossy().lines().filter_map(|line| {
                line.split('\t')
                    .nth(1)?
                    .strip_prefix("refs/heads/")
                    .filter(|name| !name.contains('\u{fffd}'))
                    .map(str::to_owned)
            }));
            scope.gone = scope
                .chosen
                .iter()
                .filter(|branch| !available.contains(*branch))
                .cloned()
                .collect();
        } else {
            available.extend(
                self.tracking_copies(remote)?
                    .into_iter()
                    .filter_map(|name| name.strip_prefix(&prefix).map(str::to_owned)),
            );
        }
        available.extend(scope.chosen.iter().cloned());
        scope.followed = self.followed_branches(remote)?.into_iter().collect();
        scope.available = available.into_iter().collect();
        Ok(scope)
    }

    /// This clone's copies of `remote`'s branches (full ref names), not
    /// counting its HEAD or the copies of another remote whose name
    /// starts with this one's (`origin/fork`).
    fn tracking_copies(&self, remote: &str) -> Result<Vec<String>> {
        let git = self.git();
        let prefix = format!("refs/remotes/{remote}/");
        let output = git.run(
            &git.command(["for-each-ref", "--format=%(refname)", prefix.as_str()])
                .cwd(self.root()),
        )?;
        let mut nested: Vec<String> = self
            .remote_names()?
            .into_iter()
            .filter_map(|other| {
                other
                    .strip_prefix(&format!("{remote}/"))
                    .map(|_| format!("refs/remotes/{other}/"))
            })
            .collect();
        // Copies other fetch lines bring in, such as pull requests under
        // origin/pr/: not branches, and theirs to keep.
        nested.extend(
            self.fetch_lines(remote, false)?
                .iter()
                .filter(|line| standard_line(remote, line).is_none())
                .filter_map(|line| line.split_once(':').map(|(_, to)| to))
                .filter(|to| to.starts_with(&prefix))
                .map(|to| to.trim_end_matches('*').to_owned()),
        );
        Ok(output
            .stdout_lossy()
            .lines()
            .filter(|name| *name != format!("{prefix}HEAD") && !name.contains('\u{fffd}'))
            .filter(|name| !nested.iter().any(|other| name.starts_with(other.as_str())))
            .map(str::to_owned)
            .collect())
    }

    /// The branches of `remote` that local branches follow, read from
    /// `branch.<name>.remote` and `.merge`: `%(upstream)` goes through
    /// the fetch lines, so it misses branches no longer fetched.
    fn followed_branches(&self, remote: &str) -> Result<BTreeSet<String>> {
        let git = self.git();
        let output = git.run_unchecked(
            &git.command(["config", "--get-regexp", r"^branch\..*\.(remote|merge)$"])
                .cwd(self.root()),
        )?;
        let mut remotes = HashMap::<String, String>::new();
        let mut merges: Vec<(String, String)> = Vec::new();
        for line in output.stdout_lossy().lines() {
            let Some((key, value)) = line.rsplit_once(' ') else {
                continue;
            };
            let Some(key) = key.strip_prefix("branch.") else {
                continue;
            };
            if let Some(branch) = key.strip_suffix(".remote") {
                remotes.insert(branch.to_owned(), value.to_owned());
            } else if let Some(branch) = key.strip_suffix(".merge") {
                merges.push((branch.to_owned(), value.to_owned()));
            }
        }
        Ok(merges
            .into_iter()
            .filter(|(branch, _)| remotes.get(branch).is_some_and(|r| r == remote))
            .filter_map(|(_, merge)| merge.strip_prefix("refs/heads/").map(str::to_owned))
            .collect())
    }

    pub(crate) fn remote_names(&self) -> Result<Vec<String>> {
        let git = self.git();
        let output = git.run(&git.command(["remote"]).cwd(self.root()))?;
        Ok(output.stdout_lossy().lines().map(str::to_owned).collect())
    }

    /// Makes Fetch bring in every branch of `remote` (`branches` is
    /// `None`) or only `branches`, keeping its other fetch lines. With
    /// `remove_others`, this clone's copies of the branches left out are
    /// deleted, since fetching would no longer update or prune them;
    /// copies a local branch follows are kept.
    ///
    /// # Errors
    /// When no branch is chosen, the settings can't be changed here, or
    /// Git can't change them.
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
        if let Some(problem) = self.fetch_scope_problem(remote)? {
            return Err(Error::Refused(problem));
        }
        let before = self.fetch_lines(remote, true)?;
        let mut lines: Vec<String> = match branches {
            None => vec![format!("+refs/heads/*:refs/remotes/{remote}/*")],
            Some(branches) => branches
                .iter()
                .map(|branch| format!("+refs/heads/{branch}:refs/remotes/{remote}/{branch}"))
                .collect(),
        };
        lines.extend(
            before
                .iter()
                .filter(|line| standard_line(remote, line).is_none())
                .cloned(),
        );
        if let Err(error) = self.write_fetch_lines(remote, &lines) {
            // Without fetch lines, Fetch would bring in nothing.
            let _ = self.write_fetch_lines(remote, &before);
            return Err(error);
        }
        let Some(branches) = branches.filter(|_| remove_others) else {
            return Ok(());
        };
        self.remove_copies(remote, branches)
    }

    fn write_fetch_lines(&self, remote: &str, lines: &[String]) -> Result<()> {
        let key = format!("remote.{remote}.fetch");
        let git = self.git();
        let Some((first, rest)) = lines.split_first() else {
            return Ok(());
        };
        // One rewrite replaces them all, so there is never a moment with
        // no fetch lines.
        git.run(
            &git.command([
                "config",
                "--local",
                "--replace-all",
                key.as_str(),
                first.as_str(),
            ])
            .cwd(self.root()),
        )?;
        for line in rest {
            git.run(
                &git.command(["config", "--local", "--add", key.as_str(), line.as_str()])
                    .cwd(self.root()),
            )?;
        }
        Ok(())
    }

    /// Deletes this clone's copies of `remote`'s branches other than
    /// `kept`, except ones a local branch follows.
    fn remove_copies(&self, remote: &str, kept: &[String]) -> Result<()> {
        let git = self.git();
        let prefix = format!("refs/remotes/{remote}/");
        let followed = self.followed_branches(remote)?;
        let kept: HashSet<&str> = kept.iter().map(String::as_str).collect();
        let mut stdin: Vec<u8> = Vec::new();
        let mut removed: HashSet<String> = HashSet::new();
        for name in self.tracking_copies(remote)? {
            let Some(branch) = name.strip_prefix(&prefix) else {
                continue;
            };
            if !kept.contains(branch) && !followed.contains(branch) {
                stdin.extend_from_slice(format!("delete {name}\0\0").as_bytes());
                removed.insert(name);
            }
        }
        // The remote's HEAD names one of its branches: if that copy goes,
        // so does HEAD, which would otherwise point at nothing.
        let head = format!("{prefix}HEAD");
        let target = git.run_unchecked(
            &git.command(["symbolic-ref", "-q", head.as_str()])
                .cwd(self.root()),
        )?;
        if removed.contains(target.stdout_lossy().trim()) {
            stdin.extend_from_slice(format!("option no-deref\0delete {head}\0\0").as_bytes());
        }
        if !stdin.is_empty() {
            git.run(
                &git.command(["update-ref", "-z", "--stdin"])
                    .cwd(self.root())
                    .stdin(stdin),
            )?;
        }
        Ok(())
    }
}

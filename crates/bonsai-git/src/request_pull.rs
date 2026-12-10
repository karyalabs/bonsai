//! A pull request summary for maintainers who pull by email
//! (`git request-pull`): where to pull from, what changed and by whom.

use crate::{CancelToken, Repository, Result};

impl Repository {
    /// The `git request-pull` text asking to pull `branch`, as pushed,
    /// from where it was pushed, onto `base` (a branch name such as
    /// `origin/main`). Without a base, the branch's upstream when it pushes
    /// somewhere else (a fork), else the push remote's default branch.
    ///
    /// Refuses before the branch is pushed, or while it has commits that
    /// aren't. Credentials in the remote's address are left out of the
    /// text. Asks the remote whether it has the branch (`ls-remote`).
    pub fn request_pull(
        &self,
        branch: &str,
        base: Option<&str>,
        cancel: Option<CancelToken>,
    ) -> Result<String> {
        if branch.starts_with('-') || base.is_some_and(|base| base.starts_with('-')) {
            return Err(crate::Error::Refused("That isn't a branch.".to_owned()));
        }
        let read = |args: &[&str]| -> Result<String> {
            let git = self.git();
            let output = git.run_unchecked(&git.command(args.iter().copied()).cwd(self.root()))?;
            Ok(if output.status.success() {
                output.stdout_lossy().trim().to_owned()
            } else {
                String::new()
            })
        };
        let full = format!("refs/heads/{branch}");
        let config = |key: &str| read(&["config", "--get", key]);
        let fields = read(&[
            "for-each-ref",
            "--format=%(push:remoteref)%00%(upstream:short)%00%(upstream:remotename)%00%(upstream:remoteref)",
            &full,
        ])?;
        let mut fields = fields.split('\0');
        let mut next = || fields.next().unwrap_or_default().to_owned();
        let (push_ref, upstream, upstream_remote, upstream_ref) = (next(), next(), next(), next());
        // Where `git push` sends it, as Git picks the remote: Git's own
        // %(push) is empty for a fork under the default push.default.
        let remotes = read(&["remote"])?;
        let remotes: Vec<&str> = remotes.lines().collect();
        let remote = [
            config(&format!("branch.{branch}.pushRemote"))?,
            config("remote.pushDefault")?,
            upstream_remote.clone(),
        ]
        .into_iter()
        .find(|remote| !remote.is_empty() && remote != ".")
        .or_else(|| match remotes.as_slice() {
            [only] => Some((*only).to_owned()),
            _ => remotes.contains(&"origin").then(|| "origin".to_owned()),
        })
        .filter(|remote| remotes.contains(&remote.as_str()));
        let not_pushed = || {
            crate::Error::Refused(format!(
                "Push {branch} first, so there's something to pull."
            ))
        };
        let Some(remote) = remote else {
            return Err(not_pushed());
        };
        // Its name there: a push refspec's, the upstream's when
        // push.default is upstream, else its own.
        let remote_branch = if let Some(name) = push_ref.strip_prefix("refs/heads/") {
            name.to_owned()
        } else if remote == upstream_remote
            && config("push.default")? == "upstream"
            && let Some(name) = upstream_ref.strip_prefix("refs/heads/")
        {
            name.to_owned()
        } else {
            branch.to_owned()
        };
        let tracking = format!("refs/remotes/{remote}/{remote_branch}");
        let local = read(&["rev-parse", "--verify", "--quiet", &full])?;
        let pushed = read(&["rev-parse", "--verify", "--quiet", &tracking])?;
        if pushed.is_empty() {
            return Err(not_pushed());
        }
        if local != pushed {
            return Err(crate::Error::Refused(format!(
                "{branch} has changes that aren't pushed yet. Push it first, so the summary matches what's there."
            )));
        }
        let exists = |name: &str| -> Result<bool> {
            Ok(!read(&[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/remotes/{name}"),
            ])?
            .is_empty())
        };
        let base = match base {
            Some(base) => base.to_owned(),
            // A fork: what it merges into is the upstream.
            None if !upstream.is_empty() && upstream_remote != remote && upstream_remote != "." => {
                upstream
            }
            None => {
                let head = read(&[
                    "symbolic-ref",
                    "--quiet",
                    "--short",
                    &format!("refs/remotes/{remote}/HEAD"),
                ])?;
                let same_remote_upstream = (!upstream.is_empty()
                    && upstream_remote == remote
                    && upstream_ref != format!("refs/heads/{remote_branch}"))
                .then_some(upstream);
                let mut found = None;
                for candidate in [Some(head), same_remote_upstream]
                    .into_iter()
                    .flatten()
                    .chain(["main", "master"].map(|name| format!("{remote}/{name}")))
                {
                    if !candidate.is_empty() && exists(&candidate)? {
                        found = Some(candidate);
                        break;
                    }
                }
                found.ok_or_else(|| {
                    crate::Error::Refused(format!(
                        "Bonsai couldn't tell which branch {remote} merges into. Set {remote}'s default branch, or track the branch it merges into."
                    ))
                })?
            }
        };
        let new_commits = read(&["rev-list", "--count", &format!("{base}..{full}")])?;
        if new_commits.is_empty() || new_commits == "0" {
            return Err(crate::Error::Refused(format!(
                "{branch} has nothing {base} doesn't have, so there's nothing to pull."
            )));
        }
        // The address people pull from, not a push-only one.
        let url = read(&["remote", "get-url", "--", &remote])?;
        if url.is_empty() {
            return Err(crate::Error::Refused(format!(
                "{remote} isn't a remote here."
            )));
        }
        let end = if remote_branch == branch {
            full.clone()
        } else {
            format!("{full}:{remote_branch}")
        };
        let git = self.git();
        let mut command = git
            .command(["request-pull", &base, &url, &end])
            .cwd(self.root())
            .env("LC_ALL", "C")
            .timeout(std::time::Duration::from_secs(60));
        if let Some(cancel) = cancel {
            command = command.cancel(cancel);
        }
        let output = git.run_unchecked(&command)?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        // Couldn't reach it, or sign in: Git's own words say why.
        let fatal: Vec<&str> = stderr
            .lines()
            .filter(|line| line.starts_with("fatal:"))
            .collect();
        if !fatal.is_empty() {
            return Err(crate::Error::Refused(crate::redact::strip_userinfo(
                &fatal.join("\n"),
            )));
        }
        if stderr.contains("No match for commit") || stderr.contains("Are you sure you pushed") {
            return Err(crate::Error::Refused(format!(
                "{remote} doesn't have {branch} as it is here yet. Push it, then try again."
            )));
        }
        if !output.status.success() {
            return Err(crate::Error::Refused(crate::redact::strip_userinfo(
                stderr.trim(),
            )));
        }
        Ok(output
            .stdout_lossy()
            .replace(&url, &crate::redact::strip_userinfo(&url)))
    }
}

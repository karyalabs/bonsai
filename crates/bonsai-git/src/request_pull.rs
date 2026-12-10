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
        let fields = read(&[
            "for-each-ref",
            "--format=%(push:remotename)%00%(push:remoteref)%00%(push)%00%(upstream:short)%00%(upstream:remotename)",
            &full,
        ])?;
        let mut fields = fields.split('\0');
        let mut next = || fields.next().unwrap_or_default().to_owned();
        let (remote, remote_ref, tracking, upstream, upstream_remote) =
            (next(), next(), next(), next(), next());
        let not_pushed = || {
            crate::Error::Refused(format!(
                "Push {branch} first, so there's something to pull."
            ))
        };
        if remote.is_empty() || remote == "." || tracking.is_empty() {
            return Err(not_pushed());
        }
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
        let base = match base {
            Some(base) => base.to_owned(),
            None if !upstream.is_empty() && upstream_remote != remote => upstream,
            None => {
                let head = read(&[
                    "symbolic-ref",
                    "--quiet",
                    "--short",
                    &format!("refs/remotes/{remote}/HEAD"),
                ])?;
                if head.is_empty() {
                    return Err(crate::Error::Refused(format!(
                        "Bonsai couldn't tell which branch {remote} merges into. Choose one to compare with."
                    )));
                }
                head
            }
        };
        let url = read(&["remote", "get-url", "--push", "--", &remote])?;
        if url.is_empty() {
            return Err(crate::Error::Refused(format!(
                "{remote} isn't a remote here."
            )));
        }
        let remote_branch = remote_ref.strip_prefix("refs/heads/").unwrap_or(branch);
        let end = if remote_branch == branch {
            branch.to_owned()
        } else {
            format!("{branch}:{remote_branch}")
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

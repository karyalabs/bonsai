//! Why a Gitea or Forgejo pull request can't be merged yet: whether it
//! merges cleanly, and what its base branch's protection asks for, as the
//! branch reports it to anyone who can read the repository. The protection
//! rules themselves need a repository admin, so they aren't read.

use serde::Deserialize;

use super::Gitea;
use crate::{
    CheckState, ForkHead, HttpClient, MergeBlocker, MergeReadiness, Provider as _, Result,
    percent_encode, readiness::glob_matches,
};

impl<C: HttpClient> Gitea<C> {
    pub(super) async fn readiness(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
    ) -> Result<Option<MergeReadiness>> {
        let repo = self.repo_url(full_name)?;
        let pull: Pull = self.get(token, format!("{repo}/pulls/{number}")).await?;
        let branch = pull
            .base
            .name
            .split('/')
            .map(percent_encode)
            .collect::<Vec<_>>()
            .join("/");
        let branch: Option<Branch> =
            match self.get(token, format!("{repo}/branches/{branch}")).await {
                Ok(branch) => Some(branch),
                // A branch that can't be read (404, 403) has no rules
                // Bonsai can name. A host that couldn't be reached
                // hasn't said so: the read fails, to be made again.
                Err(error) if error.is_no_answer() => return Err(error),
                Err(_) => None,
            };
        let protected = branch.as_ref().filter(|b| b.protected);
        let reviews: Vec<Review> = match protected {
            Some(_) => answered(
                self.newest_pages(token, format!("{repo}/pulls/{number}/reviews?limit=50"))
                    .await,
            )?
            .unwrap_or_default(),
            None => Vec::new(),
        };
        let checks = match (protected, pull.head.sha.as_deref()) {
            (Some(b), Some(sha)) if b.enable_status_check => {
                answered(self.checks(token, full_name, sha).await)?.unwrap_or_default()
            }
            _ => Vec::new(),
        };
        let reported: Vec<(String, CheckState)> =
            checks.into_iter().map(|c| (c.name, c.state)).collect();
        // A request for changes holds the merge only when the rule says
        // so, which it doesn't unless asked to. The rule is an admin's to
        // read: anyone else isn't told changes requested block.
        let rejected = reviews
            .iter()
            .any(|r| r.official && !r.dismissed && r.state == "REQUEST_CHANGES");
        let rule = protected
            .filter(|_| rejected)
            .and_then(|b| b.effective_branch_protection_name.as_deref())
            .filter(|name| !name.is_empty());
        let blocks_on_rejection = match rule {
            Some(rule) => {
                let rule = rule
                    .split('/')
                    .map(percent_encode)
                    .collect::<Vec<_>>()
                    .join("/");
                answered(
                    self.get::<Protection>(token, format!("{repo}/branch_protections/{rule}"))
                        .await,
                )?
                .is_some_and(|p| p.block_on_rejected_reviews)
            }
            None => false,
        };
        let mut readiness = readiness(&pull, protected, &reviews, &reported, blocks_on_rejection);
        readiness.fork = fork(pull, full_name);
        Ok(Some(readiness))
    }
}

/// What a read that fills in the merge's rules answered: `None` when the
/// host won't say (404, or 403 for what only an admin reads). A host
/// that couldn't be reached hasn't said: that fails the whole read, so
/// what showed before stays and is asked for again, rather than a
/// request for changes or a failing check reading as none.
fn answered<T>(read: Result<T>) -> Result<Option<T>> {
    match read {
        Ok(read) => Ok(Some(read)),
        Err(error) if error.is_no_answer() => Err(error),
        Err(_) => Ok(None),
    }
}

/// The fork a pull request's branch is in, unless it is this repository
/// or was deleted.
fn fork(pull: Pull, full_name: &str) -> Option<ForkHead> {
    let repo = pull.head.repo?;
    if repo.full_name.is_empty() || repo.full_name.eq_ignore_ascii_case(full_name) {
        return None;
    }
    Some(ForkHead {
        owner: repo.owner?.login,
        https_url: repo.clone_url.filter(|url| !url.is_empty())?,
        ssh_url: repo.ssh_url.filter(|url| !url.is_empty()),
        maintainers_can_push: pull.allow_maintainer_edit,
    })
}

fn readiness(
    pull: &Pull,
    branch: Option<&Branch>,
    reviews: &[Review],
    checks: &[(String, CheckState)],
    blocks_on_rejection: bool,
) -> MergeReadiness {
    let mut blockers = Vec::new();
    if pull.draft {
        blockers.push(MergeBlocker::Draft);
    } else if !pull.mergeable {
        // Gitea's `mergeable` is false while it checks, as it does after
        // every push, as well as on a conflict or when the branches are
        // unrelated, and one answer doesn't say which. Asked again a
        // moment later, a lasting "no" is a conflict.
        blockers.push(MergeBlocker::Checking);
    }
    if let Some(branch) = branch {
        if branch.enable_status_check {
            let (mut failing, mut pending) = (Vec::new(), Vec::new());
            for pattern in branch.status_check_contexts.iter().flatten() {
                let matched: Vec<&(String, CheckState)> = checks
                    .iter()
                    .filter(|(name, _)| glob_matches(pattern, name))
                    .collect();
                if matched.is_empty() {
                    pending.push(pattern.clone());
                }
                for (name, state) in matched {
                    match state {
                        CheckState::Failure => failing.push(name.clone()),
                        CheckState::Pending => pending.push(name.clone()),
                        CheckState::Success | CheckState::Skipped | CheckState::Manual => {}
                    }
                }
            }
            if !failing.is_empty() {
                blockers.push(MergeBlocker::ChecksFailing(failing));
            }
            if !pending.is_empty() {
                blockers.push(MergeBlocker::ChecksPending(pending));
            }
        }
        // Only official reviews count, and only a reviewer's latest one is
        // official.
        let current = |state: &str| -> Vec<String> {
            reviews
                .iter()
                .filter(|r| r.official && !r.dismissed && r.state == state)
                .filter_map(|r| r.user.as_ref().map(|u| u.login.clone()))
                .collect()
        };
        let changes = current("REQUEST_CHANGES");
        if blocks_on_rejection && !changes.is_empty() {
            blockers.push(MergeBlocker::ChangesRequested(changes));
        }
        let approved = current("APPROVED");
        let required = u32::try_from(branch.required_approvals).unwrap_or(0);
        let have = u32::try_from(approved.len()).unwrap_or(u32::MAX);
        if required > have {
            blockers.push(MergeBlocker::Approvals {
                approved: have,
                required: Some(required),
                requested: pull
                    .requested_reviewers
                    .iter()
                    .flatten()
                    .map(|u| u.login.clone())
                    .collect(),
            });
        }
    }
    MergeReadiness {
        blockers,
        merge_queue: None,
        fork: None,
        bypass: None,
        state: None,
    }
}

#[derive(Deserialize)]
struct Pull {
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    mergeable: bool,
    base: Ref,
    head: Ref,
    #[serde(default)]
    requested_reviewers: Option<Vec<Login>>,
    /// Missing from older Gitea.
    allow_maintainer_edit: Option<bool>,
}

#[derive(Deserialize)]
struct Ref {
    #[serde(rename = "ref")]
    name: String,
    sha: Option<String>,
    repo: Option<Repo>,
}

/// The repository a branch is in. Each field may be missing, which only
/// leaves the fork unknown.
#[derive(Deserialize)]
struct Repo {
    #[serde(default)]
    full_name: String,
    clone_url: Option<String>,
    ssh_url: Option<String>,
    owner: Option<Login>,
}

#[derive(Deserialize)]
struct Login {
    login: String,
}

/// `GET /repos/{owner}/{repo}/branches/{branch}`: the protection that
/// applies, as anyone who reads the repository sees it.
#[derive(Deserialize)]
struct Branch {
    #[serde(default)]
    protected: bool,
    #[serde(default)]
    required_approvals: i64,
    #[serde(default)]
    enable_status_check: bool,
    status_check_contexts: Option<Vec<String>>,
    /// The rule that applies, to read with
    /// `GET /repos/{owner}/{repo}/branch_protections/{name}`.
    effective_branch_protection_name: Option<String>,
}

/// The part of a branch protection rule the branch itself doesn't report.
#[derive(Deserialize)]
struct Protection {
    #[serde(default)]
    block_on_rejected_reviews: bool,
}

#[derive(Deserialize)]
struct Review {
    user: Option<Login>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    official: bool,
    #[serde(default)]
    dismissed: bool,
}

//! Why a GitLab merge request can't be merged yet: its
//! `detailed_merge_status`, with its approvals and reviewers for the
//! details that status leaves out.

use serde::Deserialize;

use super::GitLab;
use crate::{Bypass, Error, ForkHead, HttpClient, MergeBlocker, MergeReadiness, Request, Result};

impl<C: HttpClient> GitLab<C> {
    pub(super) async fn readiness(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
    ) -> Result<Option<MergeReadiness>> {
        let url = format!("{}/merge_requests/{number}", self.project_url(full_name));
        // Approvals and reviewers fill in who; a host that won't say
        // still has the status. The approvals are asked with the merge
        // request.
        let (response, approvals) = futures::join!(
            self.send(Request::get(url.clone()), Some(token)),
            self.send(Request::get(format!("{url}/approvals")), Some(token)),
        );
        let merge: MergeRequest = self.parse(&response?.body)?;
        let approvals = match approvals {
            Ok(response) => self.parse::<ApprovalState>(&response.body).ok(),
            Err(_) => None,
        };
        let reviewers = if merge.detailed_merge_status == "requested_changes" {
            match self
                .send(Request::get(format!("{url}/reviewers")), Some(token))
                .await
            {
                Ok(response) => self.parse::<Vec<ReviewerState>>(&response.body).ok(),
                Err(_) => None,
            }
        } else {
            None
        };
        let fork = match (merge.source_project_id, merge.target_project_id) {
            (Some(source), Some(target)) if source != target => {
                self.fork(token, source, merge.allow_collaboration).await?
            }
            _ => None,
        };
        let mut readiness = readiness(merge, approvals, reviewers.unwrap_or_default());
        readiness.fork = fork;
        Ok(Some(readiness))
    }

    /// The fork project `id` a merge request comes from, or `None` when it
    /// can't be read, such as one that was deleted or is private.
    async fn fork(
        &self,
        token: &str,
        id: u64,
        allow_collaboration: Option<bool>,
    ) -> Result<Option<ForkHead>> {
        let url = format!("{}/projects/{id}", self.api);
        let project: Project = match self.send(Request::get(url), Some(token)).await {
            Ok(response) => match self.parse(&response.body) {
                Ok(project) => project,
                Err(_) => return Ok(None),
            },
            Err(Error::Unauthorized(host)) => return Err(Error::Unauthorized(host)),
            Err(_) => return Ok(None),
        };
        Ok(Some(ForkHead {
            owner: project.namespace.full_path,
            https_url: project.http_url_to_repo,
            ssh_url: project.ssh_url_to_repo,
            maintainers_can_push: allow_collaboration,
        }))
    }
}

fn readiness(
    merge: MergeRequest,
    approvals: Option<ApprovalState>,
    reviewers: Vec<ReviewerState>,
) -> MergeReadiness {
    let status = merge.detailed_merge_status.as_str();
    let mut blockers = Vec::new();
    if merge.draft || status == "draft_status" {
        blockers.push(MergeBlocker::Draft);
    }
    if merge.has_conflicts || status == "conflict" {
        blockers.push(MergeBlocker::Conflicts);
    }
    match status {
        "need_rebase" => blockers.push(MergeBlocker::Behind),
        "ci_must_pass" | "security_policy_pipeline_check" => {
            blockers.push(MergeBlocker::ChecksFailing(Vec::new()));
        }
        "ci_still_running" => blockers.push(MergeBlocker::ChecksPending(Vec::new())),
        "checking" | "unchecked" | "preparing" | "approvals_syncing" => {
            blockers.push(MergeBlocker::Checking);
        }
        "requested_changes" => blockers.push(MergeBlocker::ChangesRequested(
            reviewers
                .into_iter()
                .filter(|r| r.state == "requested_changes")
                .map(|r| r.user.username)
                .collect(),
        )),
        _ => {}
    }
    let left = approvals.as_ref().and_then(|a| a.approvals_left);
    if status == "not_approved" || left.is_some_and(|n| n > 0) {
        let approved_by: Vec<String> = approvals.as_ref().map_or_default(|a| {
            a.approved_by
                .iter()
                .map(|b| b.user.username.clone())
                .collect()
        });
        blockers.push(MergeBlocker::Approvals {
            approved: u32::try_from(approved_by.len()).unwrap_or(u32::MAX),
            required: approvals
                .as_ref()
                .and_then(|a| a.approvals_required)
                .filter(|n| *n > 0),
            requested: merge
                .reviewers
                .into_iter()
                .map(|r| r.username)
                .filter(|name| !approved_by.contains(name))
                .collect(),
        });
    }
    if status == "discussions_not_resolved" || merge.blocking_discussions_resolved == Some(false) {
        blockers.push(MergeBlocker::UnresolvedConversations(None));
    }
    let other = match status {
        "status_checks_must_pass" => Some("External status checks must pass."),
        "merge_request_blocked" => Some("Another merge request must merge first."),
        "merge_time" => Some("It can't merge before its scheduled time."),
        "jira_association_missing" => Some("The title or description must name a Jira issue."),
        "security_policy_violations" => Some("Its security policies must be satisfied."),
        "locked_paths" | "locked_lfs_files" => {
            Some("Files locked by someone else must be unlocked.")
        }
        "title_regex" => Some("Its title must match the project's required pattern."),
        "commits_status" => Some("Its source branch must exist and have commits."),
        _ => None,
    };
    if let Some(other) = other {
        blockers.push(MergeBlocker::Other(other.to_owned()));
    }
    MergeReadiness {
        blockers,
        merge_queue: None,
        fork: None,
        // GitLab works out the rules for this viewer: when it says the
        // merge request can merge, what else was read doesn't hold it.
        bypass: (status == "mergeable").then_some(Bypass::HostAllows),
    }
}

#[derive(Deserialize)]
struct MergeRequest {
    #[serde(default)]
    detailed_merge_status: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    has_conflicts: bool,
    blocking_discussions_resolved: Option<bool>,
    #[serde(default)]
    reviewers: Vec<Username>,
    source_project_id: Option<u64>,
    target_project_id: Option<u64>,
    /// Whether members who can merge may push to a fork's branch.
    allow_collaboration: Option<bool>,
}

/// `GET /projects/:id`: where a merge request's fork is.
#[derive(Deserialize)]
struct Project {
    http_url_to_repo: String,
    ssh_url_to_repo: Option<String>,
    namespace: Namespace,
}

#[derive(Deserialize)]
struct Namespace {
    full_path: String,
}

#[derive(Deserialize)]
struct Username {
    username: String,
}

/// `GET /projects/:id/merge_requests/:iid/approvals`: the counts are on
/// GitLab Enterprise Edition only.
#[derive(Deserialize)]
struct ApprovalState {
    approvals_required: Option<u32>,
    approvals_left: Option<u32>,
    #[serde(default)]
    approved_by: Vec<ApprovedBy>,
}

#[derive(Deserialize)]
struct ApprovedBy {
    user: Username,
}

/// One entry of `GET /projects/:id/merge_requests/:iid/reviewers`.
#[derive(Deserialize)]
struct ReviewerState {
    user: Username,
    #[serde(default)]
    state: String,
}
